# Reproducible 20-pair controlled lesson reuse benchmark

This benchmark exercises AWR's revocable lesson lifecycle on PostgreSQL 17 across 20 counterbalanced task pairs (40 work items) covering positive reuse, inapplicable-boundary auto-suspension, stale/revoked blocking, and cross-workstream authorization isolation.

## Protocol design

The suite lives in [`crates/awr-team-pg/tests/pg_lessons_ab_20pairs.rs`](../../../crates/awr-team-pg/tests/pg_lessons_ab_20pairs.rs) and runs directly against PostgreSQL 17 with app-role RLS enabled:

- **Counterbalanced ordering**: 10 pairs execute control-first (`w-pXX-ctrl` then `w-pXX-treat`) and 10 pairs execute treatment-first.
- **Stratum 1 (Pairs 1–5 — positive reuse)**: matching lessons are offered via `work.prepare` (zero DB writes), explicitly delivered via signed `offer_token`, recorded as `adopted` (3) or `adjusted` (2), and completed through independent review (`review.open` → `review.accept` → `work.complete`).
- **Stratum 2 (Pairs 6–10 — boundary auto-suspension)**: pairs 6–7 mark the boundary lesson `not_applicable` (`outcome_status = "not_adopted"`), crossing the `>= 2` counterexample threshold; pairs 8–10 verify automatic suppression (`0` further offers).
- **Stratum 3 (Pairs 11–15 — staleness & revocation safety)**: dependency document digest drift and explicit `lesson.revoke` stop all subsequent distribution and reject previously issued `offer_token` delivery attempts.
- **Stratum 4 (Pairs 16–20 — authorization isolation)**: confirmed lessons from a restricted workstream sharing identical path prefixes produce zero disclosure to unauthorized callers.

## Recorded result

Aggregate output is archived in [`lessons-ab-summary.json`](lessons-ab-summary.json):

| Metric | Recorded value |
| --- | ---: |
| Total paired tasks | 20 (10 control-first, 10 treatment-first) |
| Positive reused & independently completed | 5 (3 `adopted`, 2 `adjusted`) |
| Boundary tasks separated / auto-suppressed | 5 (2 `not_applicable`, 3 auto-suppressed) |
| Stale or revoked lesson leaks | 0 |
| Unauthorized cross-workstream leaks | 0 |
| Mandatory hard-rule regressions | 0 |
| `use_for_personnel_evaluation` | `false` |

## Reproduce

Start an isolated PostgreSQL 17 instance and run:

```sh
AWR_TEAM_TEST_DATABASE_URL="postgres://postgres:awr-test@127.0.0.1:55439/postgres" \
  cargo test --locked -p awr-team-pg --features pg-tests --test pg_lessons_ab_20pairs -- --nocapture
```

## Limits

This benchmark verifies deterministic protocol correctness, authorization isolation, automatic counterexample suppression, and PPD-031/032 stage separation on PostgreSQL 17. Live human-team blind A/B trials measuring net rework reduction and model token ROI remain a separate operational pilot.
