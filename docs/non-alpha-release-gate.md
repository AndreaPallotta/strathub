# Non-alpha release evidence

Alpha tags and manual branch builds remain available for testing. Before a
non-alpha build, the release workflow validates the evidence on each target.
The packager repeats the check before collecting installers. The checker
runs offline. It cannot place orders, validate an operator's identity or
independently authenticate a saved venue response. Human review of the
source records and separate explicit authorization are required.

## Before a funded trial

Keep the reviewed plan and redacted reports under `docs/release-evidence/`.
Never commit private checkpoints, credentials, raw order IDs or key names.
Use UTF-8 JSON with LF endings. References are checkout-relative paths
and lowercase SHA-256 digests of the reviewed files. For example, record
the output of `sha256sum docs/release-evidence/holdout.json` as
`holdout.report_sha256` alongside `holdout.report_path`.

The plan has `schema_version` 2, the intended non-alpha `tag` and the sections
below. Each section needs `status` set to `pass` and a `review_url` for a
StratHub issue, pull request or Actions run. Review the independent 48-hour
infrastructure trial separately from the strategy's held-out games.

| Plan section | Required observations |
| --- | --- |
| `paper_trial` | `audit_path`, `audit_sha256`, `replay_path`, `replay_sha256` from the same identified 48-hour trial. Require a verified restart, continuous recorder and market coverage, no processing errors, and matching account totals. |
| `holdout` | `report_path` and `report_sha256` for the complete exported scorecard. Include the frozen protocol, source build, per-game replay links, outcomes, paired P&L, routing evidence and no-trade games. The gate checks at least 30 games and recomputes calibration, settled drawdown and the paired 95% interval. |
| `demo_strategy` | `candidate` matching the approved strategy and a review of the accepted order from the demo report. |
| `demo_lifecycle` | `report_path` and `report_sha256` from [the offline demo review](execution-risk-rehearsal.md), including the matching strategy journal and forced-restart receipt. Require the complete recovery matrix, no active intent and a flat last checkpoint. |
| `production_rehearsal` | `report_path` and `report_sha256` for every execution fixture on the clean candidate revision. This supports the separate live demo review. |
| `production_preflight` | Reviewed `account_alias` and a `reports` array of `report_path` and `report_sha256` objects, one per approved market. Use the GET-only `kalshi-production-check --strategy-samples` reports. A manual price probe or a no-signal observation cannot qualify. |
| `packaging` | `build_revision` and `platforms` containing exactly `linux-x64`, `windows-x64`, `macos-arm64` and `macos-x64`. Review the clean package smoke results. |
| `canary` | `candidate`, `operator_approved`, `approved_at`, `account_alias`, `allowed_markets`, `max_order_contracts`, `max_exposure_cents`, `stop_loss_cents`, `window_started_at`, `window_ended_at` and `rollback`. Use explicit ticker strings, positive integer limits and timezone-aware ISO 8601 timestamps. |

The candidate identifies the exact `strategy_id`, `model_version` (full Git
revision), `venue` and `execution_profile`. The currently supported demo and
read-only production rehearsal use `mean_reversion_mm`, `kalshi` and
`post_only_yes_one_contract_v1`. The frozen `nfl_in_game` two-venue research
uses a different profile. Its scorecard cannot qualify the passive route.
Changing an evidence label cannot make the strategies equivalent. Keep
funded trading deferred until the same candidate has qualifying observations.

Each preflight must confirm a separate demo signing identity. All approved
markets must have the same `read_credential_fingerprint`. This digest links
reports made with the same primary read key. Verify the account alias against
the venue separately. If the key changes, repeat every market check with the
new read credential. Keep the private demo checkpoint out of the release files.

Use the intended release version in the candidate build. Record the approval
after the prerequisite checks and before the trial starts. Validate the
reviewed plan while its window is still pending or open.

```sh
python3 scripts/release-readiness.py --repository AndreaPallotta/strathub \\
  --canary-plan docs/release-evidence/approved-plan.json
```

## After a supervised trial

Keep the approved plan intact. Add `docs/release-evidence/<tag>.json` with
`schema_version` 2, the exact `tag`, `approved_plan_path`, `approved_plan_sha256`,
a reviewed `canary` result and a reviewed `kill_switch` result. Both results
must repeat the approved `candidate` and `account_alias`, include their own
passing review links and confirm `reconciled`.

- Record `routed_markets`, `largest_order_contracts`, `peak_exposure_cents`,
  `peak_loss_cents`, `first_order_at` and `last_order_at` in the canary result.
  Orders must fit the original time window, allowlist and limits.
- Record `halted`, `halted_at`, `resting_orders` and `exposure_cents` after the
  last order. Reconcile all outstanding orders and exposure to zero.
- Wait for the approved window to end. The tag must match the desktop
  version. The reviewed build must be an ancestor of the release commit.
  Changes to application, dependency, packaging or workflow sources require
  new evidence. The local check compares the committed, staged and working
  versions and flags new untracked source files. Ignored build products
  and evidence-only changes can follow the reviewed build.
