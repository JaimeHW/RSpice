# Vendored client provenance

`rspice-cloud-domain`, `rspice-cloud-contract`, `rspice-cloud-client` and
`rspice-cloud-live` are vendored, not authored here. They live in the private
RSpice-Cloud repository beside the API they are tested against, and this
workspace cannot take a git dependency on it: `deny.toml` admits only
crates.io sources. The vendored trees are read-only here; behavioural authority
stays in RSpice-Cloud.

Run `python tools/cloud/sync_vendored_client.py --source <clean-checkout>` to
import those four crates. The sync records the upstream commit and the hash of
each file; `--check` verifies the vendored files against them.
