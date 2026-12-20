# Test Design: `src/provider.rs`

Source: `src/provider.rs`

Source-SHA256: `8c967893eb36e88745c0238eef2707640f15870f99b983c8750efe2809b9a8dc`

## Test Strategy

Unit tests in `src/provider.rs` cover the filesystem round trip and the Drive identifier check. The token source of the Drive provider and `provider_from_env` are covered by `tests/it_google_oauth.rs`. The sign-in folder is resolved through `google_oauth::settings_dir`, which TC-809 also checks. No test makes a Drive request, because that needs an account.

## Test Cases

| Case ID | Input / Setup | Expected Outcome | Test Location |
| --- | --- | --- | --- |
| TC-810 | A local provider writes a digest and reads it back. | The bytes read back equal the bytes written. | src/provider.rs::ut_provider_01_local_roundtrip |
| TC-811 | Drive identifiers `abc_123-X` and `../../etc/passwd`. | The first is accepted and the second is refused. | src/provider.rs::ut_provider_02_id_validation |
| - | Statuses 408, 429, 500, 502, 503, 504, 599 and 200, 301, 400, 401, 403, 404, 409, 410, 412, 499, 600; a plain error. | Only the first group is retryable; a non-HTTP error is not. | src/provider.rs::ut_provider_06_retryable_status_classification |
| - | A loopback server answers every request with 400, 401, 403 or 404. | `drive_retry` makes exactly one request and returns the status. | src/provider.rs::ut_provider_07_drive_retry_stops_on_client_errors |
| - | A loopback server answers every request with 503, then another with 429. | `drive_retry` makes `DRIVE_MAX_RETRIES` (3) requests and returns the status. | src/provider.rs::ut_provider_08_drive_retry_repeats_server_errors_and_rate_limits |
| - | A request to a closed loopback port. | The connect error is retryable and carries no status. | src/provider.rs::ut_provider_09_transport_errors_are_retryable |
| - | `TokenCache` with a fake clock: store a token with `expires_in` 3600, 0 and 60; read at 0 s, 3539 s and 3540 s; clear. | The 3600 s token is returned until 3540 s (60 s margin) and not after; 0 and 60 are not cached; a cleared cache is empty. | src/provider.rs::ut_provider_10_token_cache_honours_expiry_with_margin |
| - | A provider with a fixed token. | `invalidate_token` returns false, so a 401 is not retried. | src/provider.rs::ut_provider_11_fixed_token_cannot_be_invalidated |
| TC-809 | As in `google_oauth.rs`. | `provider_from_env` reports the missing connection and then selects the environment token. | tests/it_google_oauth.rs::tc809_provider_token_source |

## Boundary & Failure Cases

- A Drive provider with an empty fixed token is refused at construction.
- A whitespace-only `LADON_GOOGLE_ACCESS_TOKEN` counts as unset and falls through to the stored sign-in (TC-809).
- A stored sign-in without `LADON_GOOGLE_CLIENT_ID` is reported as `Google Drive is not connected`, and no request is sent (TC-809).
- A failed refresh of a sign-in fails the request. The error text contains neither the refresh token nor the access token.
- `delete` returns an error in every case.
- A 4xx other than 408 and 429, and a reply that cannot be decoded, are never retried; a 401 on a sign-in drops the cached token and retries once with a new token.
- A sign-in whose refresh reply reports scopes without `drive.appdata` fails in appdata mode with the re-login message (`google_oauth::check_granted_scope`, see `ut_google_08`).

## Regression Scope

`engine.rs` (archive and load through a provider) and `main.rs` (`archive` command with the `google_drive` kind).
