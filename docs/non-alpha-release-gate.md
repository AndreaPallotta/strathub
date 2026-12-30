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
| `demo_strategy` | Replay-verified strategy intent accepted by the guarded demo router. |
| `production_preflight` | Separate production read-only credentials and verified account and market identity. |
| `demo_lifecycle` | Reconciled positive demo fill and bounded exit, including recovery. |
| `production_rehearsal` | Completed control matrix, including unresolved-order and account-halt handling. |
| `packaging` | `platforms` containing `linux-x64`, `windows-x64`, `macos-arm64`, and `macos-x64`. Review clean package smoke results for the candidate. |
| `kill_switch` | Reconciled canary halt and rollback evidence. |
| `canary` | Prior approval and reconciled results. Record `operator_approved`, `approved_at`, `reconciled`, `account_alias`, `allowed_markets`, `max_order_contracts`, `max_exposure_cents`, `stop_loss_cents`, `window_started_at`, `window_ended_at`, and `rollback`. The reconciled report must include `routed_markets`, `largest_order_contracts`, `peak_exposure_cents`, `peak_loss_cents`, `first_order_at`, and `last_order_at`. |

Record approval and limits before the session starts. Use timezone-aware ISO
8601 timestamps. Each reconciled observation must fit its approved limit and
each routed ticker must appear on the allowlist.

Before the trial, validate the reviewed prerequisites and approved window. Use
the same evidence fields except for canary results and the kill-switch result.

```sh
python3 scripts/release-readiness.py --repository AndreaPallotta/strathub --canary-plan PATH_TO_APPROVED_PLAN.json
```

The approval and evidence links are review records. The release gate cannot
authorize or execute a canary. Keep account IDs, credential material and raw
private account payloads outside tracked evidence. If the operator has
deferred funded trading, continue with alpha tags or non-publishing builds.
