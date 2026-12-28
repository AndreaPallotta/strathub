# Non-alpha release evidence

The tagged release packager validates a candidate before it uploads release
assets. Alpha tags retain their existing path. Manual branch builds remain
available for testing packages without publishing a release.

For a non-alpha tag, add a reviewed, credential-free
`docs/release-evidence/<tag>.json` on the candidate branch. The version in
Tauri's app manifest must match the tag. Use schema version 1 and include the
exact tag. Each evidence section has a passing `status` and a
`review_url` pointing to the corresponding StratHub issue, PR, or Actions run.

| Section | Additional fields and required evidence |
| --- | --- |
| `holdout` | `report_path` inside the checkout, pointing to a passing scorecard with verified replay bundle IDs. |
| `demo_lifecycle` | Reconciled positive demo fill and bounded exit, including recovery. |
| `production_rehearsal` | Completed control matrix, including unresolved-order and account-halt handling. |
| `packaging` | `platforms` containing `linux-x64`, `windows-x64`, `macos-arm64`, and `macos-x64`. Review clean package smoke results for the candidate. |
| `kill_switch` | Reconciled canary halt and rollback evidence. |
| `canary` | `operator_approved` and `reconciled` set to true after review, plus `account_alias`, `allowed_markets`, `max_order_contracts`, `max_exposure_cents`, `stop_loss_cents`, `window_started_at`, `window_ended_at`, and `rollback`. Record operator approval and those limits before placing any funded order. Use timezone-aware ISO 8601 timestamps. |

The approval and evidence links are review records. The release gate cannot
authorize or execute a canary. Keep account IDs, credential material and raw
private account payloads outside tracked evidence. If the operator has
deferred funded trading, continue with alpha tags or non-publishing builds.
