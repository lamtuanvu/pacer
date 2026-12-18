# M3 A1 divergences

| ID | Area | Divergence | Status |
| --- | --- | --- | --- |
| M3-A1-1 | Agent output | Output an endpoint agent writes itself (`stderr`, the journal and `protocol.jsonl`) is not redacted for `PACER_KEY_*` values. If opencode or the provider echoes the key, it lands under the run directory. The TypeScript headless path captures output raw too, so this matches it. | Follow-up: redact the key from `stderr` and the journal, or accept. |
