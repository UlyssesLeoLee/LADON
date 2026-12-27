//! Google Drive sign-in through the LADON login agent. The agent holds the Web client secret. This module makes the
//! device key, opens the sealed refresh token that the agent returns to the loopback listener, and renews access
//! tokens through the agent. No key, token or secret is printed, logged, or put in an error message.
use crate::google_oauth::{self, Tokens};
use aes_gcm::{
    aead::{Aead, KeyInit, Payload},
    Aes256Gcm, Nonce,
};
use anyhow::{anyhow, bail, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use rand::Rng;
use ring::{agreement, hkdf, rand::SystemRandom};
use serde::Deserialize;
use std::{collections::HashMap, net::TcpListener, sync::mpsc, time::Duration};

/// Agent used by official builds. `LADON_LOGIN_AGENT_URL` replaces it, for a local test server, for example.
pub const DEFAULT_AGENT_URL: &str = "https://ladon-login-agent.vercel.app";
/// Key-derivation label. It must match the agent's `DEVICE_INFO`.
const DEVICE_INFO: &[u8] = b"ladon-login-v1 device-payload";
const IV_LEN: usize = 12;
const TAG_LEN: usize = 16;
const PUBLIC_KEY_LEN: usize = 65;
const STATE_BYTES: usize = 16;
const TIMEOUT_REPLY: &str = "sign-in timed out";
const BAD_REPLY: &str = "the LADON login service sent a reply that could not be opened";
const REFRESH_REFUSED: &str = "the stored Google sign-in was refused; run `ladon google-login` again";
const AGENT_UNAVAILABLE: &str = "the LADON login service did not answer; try again later";
const NO_REFRESH_TOKEN: &str =
    "Google did not return a refresh token; revoke the access of LADON in the Google account and sign in again";

/// Agent address for this run. Only https, or http to a loopback host, is accepted.
pub fn agent_base_url() -> Result<String> {
    let raw = std::env::var("LADON_LOGIN_AGENT_URL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_AGENT_URL.to_string());
    validate_agent_url(&raw)
}

/// Checks an agent address and returns it without a trailing slash.
pub fn validate_agent_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let url = url::Url::parse(trimmed).map_err(|_| anyhow!("LADON_LOGIN_AGENT_URL is not a valid address"))?;
    let loopback = matches!(url.host_str(), Some("127.0.0.1") | Some("localhost"));
    let secure = url.scheme() == "https" || (url.scheme() == "http" && loopback);
    let bare = url.query().is_none() && url.fragment().is_none() && matches!(url.path(), "" | "/");
    if !secure || !bare {
        bail!("LADON_LOGIN_AGENT_URL must be an https address with no path");
    }
    Ok(trimmed.to_string())
}

/// Runs one sign-in through the agent and returns the refresh token. `open_url` receives the start address. The
/// sign-in fails when Google does not grant the scope that the storage mode needs.
pub async fn login(base: &str, appdata: bool, timeout: Duration, open_url: impl FnOnce(&str)) -> Result<String> {
    let mode = if appdata { "drive_appdata" } else { "drive_file" };
    let rng = SystemRandom::new();
    let device = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng)
        .map_err(|_| anyhow!("the device key could not be created"))?;
    let device_public = device
        .compute_public_key()
        .map_err(|_| anyhow!("the device key could not be created"))?
        .as_ref()
        .to_vec();
    let pk = URL_SAFE_NO_PAD.encode(&device_public);
    let state = random_state();

    let listener = TcpListener::bind(("127.0.0.1", 0)).context("the local sign-in port could not be opened")?;
    let port = listener.local_addr()?.port();
    // The listener must accept before the browser is opened, so the redirect is never missed.
    let (sender, receiver) = mpsc::channel::<Option<String>>();
    let expected_state = state.clone();
    std::thread::spawn(move || {
        let _ = sender.send(google_oauth::accept_callback(listener, timeout, &expected_state));
    });
    let start = format!("{base}/api/v1/login/start?port={port}&state={state}&mode={mode}&pk={pk}");
    open_url(start.as_str());

    // The wait blocks for up to `timeout`, so it runs on the blocking pool and leaves the runtime thread free.
    let request_line = tokio::task::spawn_blocking(move || receiver.recv_timeout(timeout).ok().flatten())
        .await
        .ok()
        .flatten()
        .ok_or_else(|| anyhow!(TIMEOUT_REPLY))?;
    let (epk, sealed) = parse_reply(&request_line, &state)?;
    let plaintext = open_payload(device, &device_public, &epk, &sealed, &state)?;
    let payload: DevicePayload = serde_json::from_slice(&plaintext).map_err(|_| anyhow!(BAD_REPLY))?;
    if payload.v != 1 || payload.mode != mode {
        bail!(BAD_REPLY);
    }
    let granted = if payload.scope.is_empty() { None } else { Some(payload.scope.as_str()) };
    google_oauth::check_granted_scope(granted, google_oauth::required_scope(appdata))?;
    if payload.refresh_token.is_empty() {
        bail!(NO_REFRESH_TOKEN);
    }
    Ok(payload.refresh_token)
}

/// Renews the access token of a stored sign-in through the agent, which holds the client secret.
pub async fn refresh(base: &str, refresh_token: &str) -> Result<Tokens> {
    let client = reqwest::Client::builder().timeout(Duration::from_secs(30)).build()?;
    let response = client
        .post(format!("{base}/api/v1/token/refresh"))
        .json(&serde_json::json!({ "refresh_token": refresh_token }))
        .send()
        .await
        .map_err(|_| anyhow!(AGENT_UNAVAILABLE))?;
    let status = response.status();
    if status == reqwest::StatusCode::UNAUTHORIZED {
        bail!(REFRESH_REFUSED);
    }
    if !status.is_success() {
        bail!(AGENT_UNAVAILABLE);
    }
    let reply: AccessReply = response.json().await.map_err(|_| anyhow!(AGENT_UNAVAILABLE))?;
    if reply.access_token.is_empty() {
        bail!(AGENT_UNAVAILABLE);
    }
    Ok(Tokens {
        access_token: reply.access_token,
        refresh_token: None,
        expires_in: reply.expires_in,
        scope: if reply.scope.is_empty() { None } else { Some(reply.scope) },
    })
}

#[derive(Deserialize)]
struct DevicePayload {
    v: u32,
    mode: String,
    scope: String,
    refresh_token: String,
}

#[derive(Deserialize)]
struct AccessReply {
    access_token: String,
    #[serde(default)]
    expires_in: u64,
    #[serde(default)]
    scope: String,
}

fn random_state() -> String {
    let mut bytes = [0u8; STATE_BYTES];
    rand::thread_rng().fill(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Reads `epk` and `sealed` from the callback request line `GET /?state=…&epk=…&sealed=… HTTP/1.1`. An `error` reply
/// becomes a fixed message. The state must match, so a stray request cannot be taken as this sign-in.
fn parse_reply(request_line: &str, expected_state: &str) -> Result<(Vec<u8>, Vec<u8>)> {
    let target = request_line
        .strip_prefix("GET ")
        .and_then(|rest| rest.split(" HTTP/").next())
        .ok_or_else(|| anyhow!(BAD_REPLY))?;
    let url = url::Url::parse(&format!("http://127.0.0.1{target}")).map_err(|_| anyhow!(BAD_REPLY))?;
    let fields: HashMap<String, String> = url.query_pairs().into_owned().collect();
    if fields.get("state").map(String::as_str) != Some(expected_state) {
        bail!("the sign-in reply did not match this request");
    }
    if let Some(code) = fields.get("error") {
        bail!(error_message(code));
    }
    let decode = |name: &str| -> Result<Vec<u8>> {
        let text = fields.get(name).ok_or_else(|| anyhow!(BAD_REPLY))?;
        URL_SAFE_NO_PAD.decode(text).map_err(|_| anyhow!(BAD_REPLY))
    };
    Ok((decode("epk")?, decode("sealed")?))
}

/// Fixed messages for the agent's error codes. Anything unknown gets a generic message.
fn error_message(code: &str) -> &'static str {
    match code {
        "access_denied" => "the Google sign-in was cancelled",
        "expired" => "the sign-in expired; start it again",
        "insufficient_scope" => "Google did not grant Drive access; run `ladon google-login` again and allow access",
        "no_refresh_token" => NO_REFRESH_TOKEN,
        _ => "the Google sign-in failed",
    }
}

/// Derives the AES key from the device's ECDH secret and decrypts the payload.
fn open_payload(
    device: agreement::EphemeralPrivateKey,
    device_public: &[u8],
    epk: &[u8],
    sealed: &[u8],
    state: &str,
) -> Result<Vec<u8>> {
    if epk.len() != PUBLIC_KEY_LEN || epk[0] != 0x04 {
        bail!(BAD_REPLY);
    }
    let peer = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, epk);
    let key = agreement::agree_ephemeral(device, &peer, |shared| derive_key(shared, epk, device_public))
        .map_err(|_| anyhow!(BAD_REPLY))??;
    open_sealed(&key, sealed, state)
}

/// HKDF-SHA256 with salt = epk ‖ device public key and the device label as info, into 32 bytes.
fn derive_key(shared: &[u8], epk: &[u8], device_public: &[u8]) -> Result<[u8; 32]> {
    struct Len32;
    impl hkdf::KeyType for Len32 {
        fn len(&self) -> usize {
            32
        }
    }
    let mut salt = Vec::with_capacity(epk.len() + device_public.len());
    salt.extend_from_slice(epk);
    salt.extend_from_slice(device_public);
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, &salt).extract(shared);
    let okm = prk.expand(&[DEVICE_INFO], Len32).map_err(|_| anyhow!(BAD_REPLY))?;
    let mut key = [0u8; 32];
    okm.fill(&mut key).map_err(|_| anyhow!(BAD_REPLY))?;
    Ok(key)
}

/// Layout: 12-byte IV, then ciphertext and the 16-byte GCM tag. The AAD binds the payload to this sign-in.
fn open_sealed(key: &[u8; 32], sealed: &[u8], state: &str) -> Result<Vec<u8>> {
    if sealed.len() < IV_LEN + TAG_LEN {
        bail!(BAD_REPLY);
    }
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| anyhow!(BAD_REPLY))?;
    let aad = format!("ladon-login-v1|{state}");
    cipher
        .decrypt(
            Nonce::from_slice(&sealed[..IV_LEN]),
            Payload { msg: &sealed[IV_LEN..], aad: aad.as_bytes() },
        )
        .map_err(|_| anyhow!(BAD_REPLY))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Fixture produced by the agent's own WebCrypto code path (ECDH, HKDF-SHA256, AES-256-GCM, AAD
    // `ladon-login-v1|<state>`). The keys are throwaway test values. They are not credentials.
    const STATE: &str = "vector-state-0123456789ab";
    const SHARED_HEX: &str = "b5a1884201bdf76be141af6f81b92448658e88f1579b1f264376c7dbc81c4ce6";
    const EPK: &str = "BOlKTqxWYT4bUa6iC3NfM2fZ_mrziQ_N-hx5bGAhOvT_JvRWX053sz7e2qhXX_-1Akjxlkx1qnW_LOuWL5R8G_o";
    const DEVICE_PUB: &str = "BKkOJJSZFRzoNEV4oOTcFRoc-9fR1moykVZfKMSw4jjGuQHrxQAfiXQ4AgDhN7z0jalR_MdZagTi31yl23Gee4E";
    const SEALED: &str = "BwcHBwcHBwcHBwcHgz3Qs2o9A7AiTN8JzDWmhL6IKP7XEkj6NG-hggszEaxtXmYcUQokeZZBHFbmIFo0oqIS1-jEWg2TwWgy0T4lroAQzh4m5O_bgZKu57po4mh7-YKg6SfifgAJkU1WbIM-NBYG5WAY6Kh7uGSDT3ptockkO56XlGNvu-59QxN4muWwv5uZZT3_mpNscrW5fybcN2k";
    const PLAINTEXT: &str = r#"{"v":1,"mode":"drive_file","scope":"https://www.googleapis.com/auth/drive.file","refresh_token":"1//vector-refresh-token-fixture"}"#;

    fn vector_key() -> [u8; 32] {
        let shared = hex::decode(SHARED_HEX).unwrap();
        let epk = URL_SAFE_NO_PAD.decode(EPK).unwrap();
        let device_public = URL_SAFE_NO_PAD.decode(DEVICE_PUB).unwrap();
        derive_key(&shared, &epk, &device_public).unwrap()
    }

    #[test]
    fn vector_from_the_agent_opens_to_the_reference_payload() {
        let sealed = URL_SAFE_NO_PAD.decode(SEALED).unwrap();
        let plain = open_sealed(&vector_key(), &sealed, STATE).unwrap();
        assert_eq!(plain, PLAINTEXT.as_bytes());
    }

    #[test]
    fn tampered_ciphertext_is_refused() {
        let mut sealed = URL_SAFE_NO_PAD.decode(SEALED).unwrap();
        let last = sealed.len() - 1;
        sealed[last] ^= 0x01;
        assert!(open_sealed(&vector_key(), &sealed, STATE).is_err());
    }

    #[test]
    fn a_different_state_is_refused() {
        let sealed = URL_SAFE_NO_PAD.decode(SEALED).unwrap();
        assert!(open_sealed(&vector_key(), &sealed, "another-state-0123456789").is_err());
    }

    #[test]
    fn short_or_mismatched_replies_are_refused() {
        assert!(open_sealed(&vector_key(), &[0u8; 20], STATE).is_err());
        assert!(parse_reply(&format!("GET /?state=other&epk={EPK}&sealed={SEALED} HTTP/1.1"), STATE).is_err());
    }

    #[test]
    fn an_epk_that_is_not_an_uncompressed_point_is_refused() {
        let device = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &SystemRandom::new()).unwrap();
        let public = device.compute_public_key().unwrap().as_ref().to_vec();
        let mut bad_epk = vec![0x02u8; PUBLIC_KEY_LEN];
        bad_epk[1] = 0x01;
        let sealed = URL_SAFE_NO_PAD.decode(SEALED).unwrap();
        assert!(open_payload(device, &public, &bad_epk, &sealed, STATE).is_err());
    }

    #[test]
    fn callback_reply_yields_epk_and_sealed() {
        let line = format!("GET /?state={STATE}&epk={EPK}&sealed={SEALED} HTTP/1.1");
        let (epk, sealed) = parse_reply(&line, STATE).unwrap();
        assert_eq!(epk, URL_SAFE_NO_PAD.decode(EPK).unwrap());
        assert_eq!(sealed, URL_SAFE_NO_PAD.decode(SEALED).unwrap());
    }

    #[test]
    fn agent_error_reply_gives_a_fixed_message() {
        let line = format!("GET /?state={STATE}&error=access_denied HTTP/1.1");
        let error = parse_reply(&line, STATE).unwrap_err().to_string();
        assert_eq!(error, "the Google sign-in was cancelled");
        let unknown = format!("GET /?state={STATE}&error=something%20odd HTTP/1.1");
        assert_eq!(parse_reply(&unknown, STATE).unwrap_err().to_string(), "the Google sign-in failed");
    }

    #[test]
    fn agent_address_rules() {
        assert_eq!(validate_agent_url("https://ladon-login-agent.vercel.app/").unwrap(), "https://ladon-login-agent.vercel.app");
        assert_eq!(validate_agent_url("http://127.0.0.1:3100").unwrap(), "http://127.0.0.1:3100");
        assert!(validate_agent_url("http://ladon-login-agent.vercel.app").is_err());
        assert!(validate_agent_url("https://ladon-login-agent.vercel.app/api").is_err());
        assert!(validate_agent_url("https://ladon-login-agent.vercel.app?x=1").is_err());
        assert!(validate_agent_url("not a url").is_err());
    }

    #[test]
    fn random_states_are_valid_and_distinct() {
        let a = random_state();
        let b = random_state();
        assert_eq!(a.len(), 22);
        assert!(a.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
        assert_ne!(a, b);
    }
}
