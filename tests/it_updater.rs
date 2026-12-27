//! Update download and checksum checks, run against a loopback HTTP server that plays the release page.
//! The live test at the end talks to GitHub; it is ignored by default and runs with `--ignored`.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;

use ladon_explorer::updater::{self, Asset, Release, Version};

/// Starts a loopback server. `respond` gets the request path and how many times that path was asked for
/// before, and returns the status and body. Returns the base address and the request counter per path.
fn serve(respond: impl Fn(&str, usize) -> (u16, Vec<u8>) + Send + Sync + 'static) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("loopback listener");
    let base = format!("http://{}", listener.local_addr().unwrap());
    let total = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&total);
    let respond = Arc::new(respond);
    thread::spawn(move || {
        let mut seen: std::collections::HashMap<String, usize> = Default::default();
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                match stream.read(&mut byte) {
                    Ok(1) => head.push(byte[0]),
                    _ => break,
                }
            }
            let line = String::from_utf8_lossy(&head).lines().next().unwrap_or_default().to_string();
            let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
            let count = seen.entry(path.clone()).or_insert(0);
            let (status, body) = respond(&path, *count);
            *count += 1;
            counter.fetch_add(1, Ordering::SeqCst);
            let reply = format!(
                "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(reply.as_bytes());
            let _ = stream.write_all(&body);
        }
    });
    (base, total)
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

fn release(base: &str, version: Version, zip: &[u8], sums_text: &str, digest: Option<String>) -> Release {
    let name = updater::setup_zip_name(version);
    let sums_name = updater::sums_name(version);
    Release {
        tag: format!("v{version}"),
        version,
        assets: vec![
            Asset { name, url: format!("{base}/zip"), size: zip.len() as u64, digest },
            Asset { name: sums_name, url: format!("{base}/sums"), size: sums_text.len() as u64, digest: None },
        ],
    }
}

fn fresh_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ladon-updater-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

const ZIP: &[u8] = b"pretend this is the setup zip of LADON";

#[tokio::test]
async fn a_download_whose_checksum_matches_is_kept() {
    let sums = format!("{}  LADON-0.5.0-Setup.zip\n", updater::sha256_hex(ZIP));
    let (base, _) = serve({
        let sums = sums.clone();
        move |path, _| match path {
            "/zip" => (200, ZIP.to_vec()),
            "/sums" => (200, sums.clone().into_bytes()),
            _ => (404, Vec::new()),
        }
    });
    let release = release(&base, Version(0, 5, 0), ZIP, &sums, None);
    let dir = fresh_dir("ok");
    let path = updater::download_verified_from(&client(), &release, &base, &dir).await.unwrap();
    assert_eq!(path, dir.join("LADON-0.5.0-Setup.zip"));
    assert_eq!(std::fs::read(&path).unwrap(), ZIP);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_download_that_never_matches_its_checksum_is_not_kept() {
    let wrong = format!("{}  LADON-0.5.0-Setup.zip\n", updater::sha256_hex(b"something else"));
    let (base, requests) = serve({
        let wrong = wrong.clone();
        move |path, _| match path {
            "/zip" => (200, ZIP.to_vec()),
            "/sums" => (200, wrong.clone().into_bytes()),
            _ => (404, Vec::new()),
        }
    });
    let release = release(&base, Version(0, 5, 0), ZIP, &wrong, None);
    let dir = fresh_dir("mismatch");
    let error = updater::download_verified_from(&client(), &release, &base, &dir).await.unwrap_err();
    assert!(error.to_string().contains("does not match"), "a mismatch is reported: {error}");
    assert!(!dir.join("LADON-0.5.0-Setup.zip").exists(), "a file that fails its checksum is not kept");
    assert_eq!(requests.load(Ordering::SeqCst), 4, "the checksum file once, then the zip on each of three attempts");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_truncated_transfer_is_retried_until_it_matches() {
    let sums = format!("{}  LADON-0.5.0-Setup.zip\n", updater::sha256_hex(ZIP));
    let (base, _) = serve({
        let sums = sums.clone();
        move |path, count| match (path, count) {
            ("/zip", 0) => (200, ZIP[..10].to_vec()),
            ("/zip", _) => (200, ZIP.to_vec()),
            ("/sums", _) => (200, sums.clone().into_bytes()),
            _ => (404, Vec::new()),
        }
    });
    let release = release(&base, Version(0, 5, 0), ZIP, &sums, None);
    let dir = fresh_dir("retry");
    let path = updater::download_verified_from(&client(), &release, &base, &dir).await.unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), ZIP, "the second transfer is the one kept");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn addresses_outside_the_release_page_are_refused_without_a_request() {
    let sums = format!("{}  LADON-0.5.0-Setup.zip\n", updater::sha256_hex(ZIP));
    let (base, hits) = serve(|_, _| (200, ZIP.to_vec()));
    let release = release(&base, Version(0, 5, 0), ZIP, &sums, None);
    let dir = fresh_dir("prefix");
    let other_prefix = "https://github.com/UlyssesLeoLee/LADON/releases/download/";
    let error = updater::download_verified_from(&client(), &release, other_prefix, &dir).await.unwrap_err();
    assert!(error.to_string().contains("release page"), "the address is refused: {error}");
    assert_eq!(hits.load(Ordering::SeqCst), 0, "nothing is fetched from a foreign address");
}

#[tokio::test]
async fn a_digest_listed_by_github_must_agree_with_the_checksum_file() {
    let sums = format!("{}  LADON-0.5.0-Setup.zip\n", updater::sha256_hex(ZIP));
    let (base, _) = serve({
        let sums = sums.clone();
        move |path, _| match path {
            "/zip" => (200, ZIP.to_vec()),
            "/sums" => (200, sums.clone().into_bytes()),
            _ => (404, Vec::new()),
        }
    });
    let disagreeing = Some(format!("sha256:{}", updater::sha256_hex(b"other")));
    let release = release(&base, Version(0, 5, 0), ZIP, &sums, disagreeing);
    let dir = fresh_dir("digest");
    let error = updater::download_verified_from(&client(), &release, &base, &dir).await.unwrap_err();
    assert!(error.to_string().contains("disagree"), "the two sources disagree: {error}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn the_release_list_from_a_server_gives_the_update() {
    let json = r#"[
      {"tag_name":"v0.4.0","draft":false,"assets":[
        {"name":"LADON-0.4.0-Setup.zip","browser_download_url":"https://example.invalid/a","size":1},
        {"name":"SHA256SUMS-0.4.0.txt","browser_download_url":"https://example.invalid/b","size":1}]},
      {"tag_name":"v0.5.0","draft":false,"assets":[
        {"name":"LADON-0.5.0-Setup.zip","browser_download_url":"https://example.invalid/c","size":1},
        {"name":"SHA256SUMS-0.5.0.txt","browser_download_url":"https://example.invalid/d","size":1}]}
    ]"#;
    let (base, _) = serve(move |_, _| (200, json.as_bytes().to_vec()));
    let releases = updater::fetch_releases(&client(), &format!("{base}/releases")).await.unwrap();
    let found = updater::newest_update(&releases, Version(0, 4, 0)).expect("0.5.0 is newer");
    assert_eq!(found.tag, "v0.5.0");
    assert!(updater::newest_update(&releases, Version(0, 5, 0)).is_none());
}

#[tokio::test]
async fn a_server_error_is_reported_not_parsed() {
    let (base, _) = serve(|_, _| (503, b"busy".to_vec()));
    let error = updater::fetch_releases(&client(), &format!("{base}/releases")).await.unwrap_err();
    assert!(error.to_string().contains("503"), "the status is reported: {error}");
}

/// Talks to GitHub. Run with `cargo test --test it_updater -- --ignored`.
#[tokio::test]
#[ignore = "talks to GitHub"]
async fn live_the_published_release_has_a_setup_zip_and_checksums() {
    let releases = updater::fetch_releases(&updater::client().unwrap(), updater::RELEASES_API).await.unwrap();
    let newest = releases.iter().max_by_key(|release| release.version).expect("the repository has releases");
    let zip = newest
        .assets
        .iter()
        .find(|asset| asset.name == updater::setup_zip_name(newest.version))
        .expect("the newest release has a setup zip");
    assert!(zip.url.starts_with(updater::DOWNLOAD_PREFIX), "the download address is the release page: {}", zip.url);

    // Checks the newest release against its own checksums, the same way an update is installed.
    let dir = fresh_dir("live");
    let path = updater::download_verified(newest, &dir).await.expect("the published zip matches its checksums");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), zip.size);
    let _ = std::fs::remove_dir_all(&dir);
}
