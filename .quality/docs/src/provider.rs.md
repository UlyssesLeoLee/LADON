# Technical Design: `src/provider.rs`

Source: `src/provider.rs`

Source-SHA256: `8c967893eb36e88745c0238eef2707640f15870f99b983c8750efe2809b9a8dc`

## Responsibility

`provider` moves encrypted objects to and from storage providers. Objects are addressed by content hash, and every payload is encrypted before it reaches this interface. Two providers exist: a filesystem provider for local and NAS folders, and a Google Drive provider.

## Dependencies

- `async_trait`, `reqwest` (Drive requests), `serde_json`, `crate::crypto::is_digest`, `crate::google_oauth` (token refresh and protected sign-in storage).

## Public Contract

- `pub trait StorageProvider`: `name`, `put(hash, encrypted) -> locator`, `get(locator) -> bytes`, `delete(locator)`.
- `pub struct FilesystemProvider`: `new(name, root)`. Objects are written to `root/<first two hex digits>/<hash>.ladon`.
- `pub struct GoogleDriveProvider { pub folder_id: Option<String>, pub use_appdata: bool }`. It is built by:
  - `GoogleDriveProvider::new(access_token, folder_id)`: a fixed access token from the environment. An empty token fails with `OAuth access token required`.
  - `GoogleDriveProvider::from_sign_in(refresh_token, folder_id)`: refreshes the access token with `google_oauth::refresh_tokens` when no valid cached token exists. The client ID comes from `OAuthClient::from_env`; without it construction fails.
  - `set_appdata(enabled)`: the application data folder and a regular folder are mutually exclusive.
- Token source of a Drive request: a fixed token is used as it is. A sign-in keeps the refreshed access token in a `Mutex`-guarded cache until 60 seconds before the `expires_in` that Google reported; a lifetime of 0 (not reported) or within the margin is not cached. After each refresh the granted scopes are checked with `google_oauth::check_granted_scope` against `google_oauth::required_scope(use_appdata)` (`drive.appdata` in appdata mode, `drive.file` otherwise); a sign-in that lacks the scope fails with a message that asks for `ladon google-login` again. A refresh failure fails the request and names no token. A Drive answer of 401 drops the cached token and the request runs once more with a freshly refreshed token; a fixed token is not retried after 401.
- Retries (`drive_retry`, at most 3 attempts, exponential backoff with jitter): only transport failures (connect, timeout, interrupted transfer) and the statuses 408, 429 and 5xx are retried. Every other 4xx and a reply that cannot be decoded are final. The token refresh itself is not retried. Retry safety of the upload: a retried session-creation POST at worst leaves an unused session, which creates no file; the content PUT is retried only against the same session URI, so one `put` creates at most one file.
- `pub fn provider_from_env(kind, path) -> Result<Box<dyn StorageProvider>>`:
  - `local` and `nas` need `path`.
  - `google_drive`: uses `LADON_GOOGLE_ACCESS_TOKEN` when set and non-empty. Otherwise it uses the sign-in stored in the settings folder (`google_oauth::load_refresh_token`). When neither exists it fails with `Google Drive is not connected`.
  - The sign-in is read from `google_oauth::settings_dir()`. The refresh token needs the client ID from `OAuthClient::from_env`; without it the provider fails with the same message.
  - The folder comes from `LADON_GOOGLE_FOLDER_ID`. `LADON_GOOGLE_MODE=appdata` selects the application data folder.
- Drive file IDs are validated against `A-Z a-z 0-9 _ -`, at most 256 characters.
- The resumable upload location must start with `https://www.googleapis.com/` or `https://www.google.com/`.

## Limits

- `delete` is disabled in this release; deletion needs a retention and approval step.
- Constructing a Drive provider sends no request. The first request that needs a token refreshes it.
- A sign-in provider caches the access token in memory only, for its reported lifetime less 60 seconds. A revoked sign-in fails on the first request after the cached token expires or is answered with 401.

## Dependencies (upstream)

`google_oauth` supplies the sign-in storage and the token refresh used by `GoogleDriveProvider::from_sign_in`. `engine` and `main` depend on the provider types.

## Change Notes

The Drive provider stores its token source in a private field. Code outside this module uses `GoogleDriveProvider::new` for a fixed token, and `provider_from_env` for the environment or the stored sign-in. A fixed token is no longer exposed as a public field.

- The sign-in access token is cached with its expiry instead of being refreshed before every request; a 401 forces one refresh and one more attempt. `drive_retry` no longer retries 4xx answers or undecodable replies. Appdata mode checks that the sign-in grants `drive.appdata`.
