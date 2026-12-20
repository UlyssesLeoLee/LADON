# Technical Design: `src/google_oauth.rs`

Source: `src/google_oauth.rs`

Source-SHA256: `8e03d2cc59f9ff26d954612c568a3f794698394f08f84ef760cda70458b82349`

## Responsibility

`google_oauth` signs the desktop application in to Google Drive with the OAuth 2.0 authorization code flow and PKCE (RFC 7636) over a loopback redirect (RFC 8252). It produces a refresh token, stores that token only in protected form on this machine, exchanges codes, and refreshes access tokens. The scopes requested are `https://www.googleapis.com/auth/drive.file`, which covers only files that LADON creates, and `https://www.googleapis.com/auth/drive.appdata`, which covers the hidden application data folder used by `LADON_GOOGLE_MODE=appdata`. The module never writes a token, a code or a verifier to a log, an error message or a reply.

## Dependencies

- `sha2` (SHA-256 for the code challenge), `rand` (verifier and state), `reqwest` with rustls and json (token endpoint), `serde_json` (token response), `anyhow`.
- `std::net::TcpListener`, `std::sync::mpsc` and `std::thread` for the loopback redirect.
- On Windows, `crypt32.dll` (`CryptProtectData`, `CryptUnprotectData`) and `kernel32.dll` (`LocalFree`) for the protected storage.

## Configuration

- `LADON_GOOGLE_CLIENT_ID` (required): OAuth client ID of a Desktop application in the Google Cloud console. The code has no default value.
- `LADON_GOOGLE_CLIENT_SECRET` (optional): client secret. It is sent with token requests when set.

## Public Contract

- `pub struct OAuthClient { pub client_id: String, pub client_secret: Option<String> }`
  - `OAuthClient::from_env() -> Result<OAuthClient>`: reads the two variables. A missing or blank client ID fails with `LADON_GOOGLE_CLIENT_ID is not set`.
  - `OAuthClient` implements `Debug` with the client secret shown as `<redacted>`.
- `pub const SCOPE: &str = "https://www.googleapis.com/auth/drive.file";`
- `pub const APPDATA_SCOPE: &str = "https://www.googleapis.com/auth/drive.appdata";`
- `pub const REQUESTED_SCOPES: &str`: `SCOPE` and `APPDATA_SCOPE` separated by one space; the `scope` value of the authorization URL. One sign-in serves either storage mode.
- `pub fn appdata_mode_from_env() -> bool`: true when `LADON_GOOGLE_MODE` is `appdata`.
- `pub fn required_scope(appdata: bool) -> &'static str`: `APPDATA_SCOPE` for appdata mode, `SCOPE` otherwise.
- `pub fn check_granted_scope(granted: Option<&str>, required: &str) -> Result<()>`: fails with `the Google sign-in does not grant the scope <required>; run `ladon google-login` again and allow access` when the space-separated `granted` list is known and lacks `required`. `None` (Google did not report the scopes) is accepted.
- `pub fn new_code_verifier() -> String`: 64 characters from `A-Z a-z 0-9 - . _ ~`, drawn from `rand::thread_rng`.
- `pub fn code_challenge(verifier: &str) -> String`: `base64url(SHA-256(verifier))` without padding.
- `pub fn base64url(bytes: &[u8]) -> String`: the RFC 4648 section 5 alphabet, without padding.
- `pub fn percent_encode(text: &str) -> String`: every byte outside `A-Z a-z 0-9 - . _ ~` becomes `%XX` with uppercase hexadecimal digits.
- `pub fn percent_decode(text: &str) -> Result<String>`: decodes `%XX` and maps `+` to a space. An invalid escape or a result that is not UTF-8 is an error.
- `pub fn authorization_url(client: &OAuthClient, redirect_uri: &str, challenge: &str, state: &str) -> String`: `https://accounts.google.com/o/oauth2/v2/auth` with the query parameters, in this order: `client_id`, `redirect_uri`, `response_type=code`, `scope`, `code_challenge`, `code_challenge_method=S256`, `state`, `access_type=offline`, `prompt=consent`. Every value is percent-encoded.
- `pub fn parse_callback(request_line: &str, expected_state: &str) -> Result<String>`: accepts `GET /?<query> HTTP/1.x` and returns the authorization code.
  - A query with an `error` parameter fails with `authorization was not completed`.
  - A missing or different `state` fails with `state does not match`.
  - A missing or empty `code` fails with `authorization code is missing`.
  - No error text contains a query value.
- `pub struct Tokens { pub access_token: String, pub refresh_token: Option<String>, pub expires_in: u64, pub scope: Option<String> }`. `scope` is the granted scope list from the token reply, `None` when absent. Its `Debug` implementation prints `<redacted>` for both token fields.
- `pub async fn exchange_code(client: &OAuthClient, redirect_uri: &str, code: &str, verifier: &str) -> Result<Tokens>`: POSTs an `application/x-www-form-urlencoded` body to `https://oauth2.googleapis.com/token` with `grant_type=authorization_code`. A non-success status fails with `token exchange failed (HTTP <status>)`, and the response body is not included.
- `pub async fn refresh_tokens(client: &OAuthClient, refresh_token: &str) -> Result<Tokens>`: POSTs `grant_type=refresh_token` and returns the access token with its `expires_in` and granted `scope`. A failure is `access token refresh failed`.
- `pub async fn refresh_access_token(client: &OAuthClient, refresh_token: &str) -> Result<String>`: `refresh_tokens` reduced to the access token.
- `pub async fn login(client: &OAuthClient, open_url: impl FnOnce(&str), timeout: Duration) -> Result<String>`:
  1. Binds `127.0.0.1` on an ephemeral port. The redirect URI is `http://127.0.0.1:<port>/`.
  2. Generates the verifier and a 32-character state.
  3. Starts accepting on the listener, then calls `open_url` with the authorization URL. Accepting starts before the URL is opened, so the redirect is not missed.
  4. Waits up to `timeout` for the callback. The blocking wait runs on the Tokio blocking pool (`spawn_blocking`), so the runtime thread is not held. A connection whose request line is `GET /?<query> HTTP/1.x` with a `state` equal to the expected state is answered with a fixed HTML page, and its request line is passed on; any other connection is answered with `404 Not Found` and accepting continues. The listener is closed after the callback. When no callback arrives before the deadline, accepting stops.
  5. Parses the callback, exchanges the code, checks with `check_granted_scope` that Google granted `required_scope(appdata_mode_from_env())`, and returns the refresh token.
  - Without a request in time the result is `sign-in timed out`.
  - When Google returns no refresh token the result is `Google did not return a refresh token; revoke the access of LADON in the Google account and sign in again`.
- `pub fn settings_dir() -> Option<PathBuf>`: the folder that holds the sign-in. It is the value of `LADON_SETTINGS_DIR` when that variable is set, otherwise `%LOCALAPPDATA%\LADON`. `None` when neither is available.
- `pub fn token_path(settings_dir: &Path) -> PathBuf`: `settings_dir/google-token.bin`.
- `pub fn save_refresh_token(settings_dir: &Path, refresh_token: &str) -> Result<()>`: writes the protected bytes to a temporary file and renames it over the token file. The protection is the current-user DPAPI scope with the description `LADON Google Drive`. Off Windows the result is `protected storage is available on Windows only`.
- `pub fn load_refresh_token(settings_dir: &Path) -> Result<Option<String>>`: `None` when the file is absent. An unreadable file fails with `stored sign-in is unreadable`.
- `pub fn delete_refresh_token(settings_dir: &Path) -> Result<()>`: removes the token file when present. Calling it again is not an error.

## Protection

- The refresh token leaves memory only as the DPAPI output. The plain value is never written to disk.
- DPAPI binds the stored value to the Windows user who saved it.
- The loopback page is fixed HTML and never repeats any part of the request.

## Limits

- The loopback listener serves connections until the callback arrives or the deadline passes; a connection without the expected state gets a 404. A connection that sends nothing holds the loop for its read timeout of ten seconds.
- This module caches no access token; `provider` caches it for its reported lifetime.
- The granted scopes are not stored with the refresh token. A stored sign-in that lacks the scope of the storage mode is detected on its next refresh, from the `scope` field of the refresh reply.

## Change Notes

This module is new. It adds no change to an existing public function.

- Sign-in requests `drive.file` and `drive.appdata`. Exchange and refresh report the granted scopes, and a missing required scope fails with a re-login message. The callback wait no longer blocks the async runtime thread.
