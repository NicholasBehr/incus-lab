# Incus observation schemas

Each file describes one Kafka topic's UTF-8 JSON value in JSON Schema
Draft 2020-12.

## Release notifications

`github.releases.v1` uses the repository name as key and a `ReleaseHint`
value containing the repository, full revision and numeric run ID. Use
`events schema releases` to inspect it. A valid notification may wake the
catalog scanner. It does not select an image, URL, revision or operation.
The scanner always rediscovers releases and verifies them independently.
Replays are expected. A consumer can safely combine many hints into one
reconciliation.

## Incus observations

For `incus.*.v1` the key is the UTF-8 string `source/subject`. These are
current observations with expiry, so receiving a record alone never proves
that the subject is still healthy. See [broker semantics](../../../docs/kafka.md)
for retention, source naming and inventory reconciliation.

Handle a Kafka null value before decoding JSON. On health, backup and
deployment topics it removes a guest key. Always reconcile with fresh
inventory even when a tombstone was missed.

1. Check the topic, key and expected publisher source. A Kafka ACL controls
   topic access. The value's source field is a publisher assertion.
2. Validate the envelope and matching subject payload. For guest subjects
   compare the instance name in the subject with `data.name`, then check
   `instance_id` against fresh inventory. Ignore extra fields when reading.
3. Ignore future observations and consider a sample stale at
   `observed_at_ms + valid_for_seconds * 1000`. Compare timestamps before
   replacing newer state. An unavailable or expired source means unknown.
   Backup payload fields such as `last_capture` and `next_dispatch` use Unix
   seconds. Deployment reports use Unix seconds for `github_observed_at` and
   omit a usable upstream version when `github_stale` is true. Envelope and job timestamps ending in `_ms` use Unix milliseconds.

Use `events schema health` to inspect a schema locally. Rust readers can use
the [event-contract crate](../contract/src/lib.rs) with default features,
deserialize `Observation`, check its key, and call `Topic::validate` with the
expected source and current Unix time in milliseconds. The publisher enables
the stricter `publisher` feature to catch accidental extra fields.

To update a contract, edit the Rust types and run the following commands
from `packages/event-publisher`.

```sh
cargo run -p event-contract --example export
cargo test -p event-contract
cargo test -p event-contract --features publisher
```

CI checks generated schemas for drift and compares versioned schemas with
the base revision. Add optional fields only. Preserve existing files and
use a new topic version for changes to types, required fields, units,
keys or semantics. Review semantic changes manually.
