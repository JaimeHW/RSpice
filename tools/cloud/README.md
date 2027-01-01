# Vendored client provenance

The [Cloud manifest](vendor-manifest.json) pins the RSpice-Cloud commit
and file hashes for `rspice-cloud-domain`, `rspice-cloud-contract`,
`rspice-cloud-client` and `rspice-cloud-live`. The RSpice build uses these
copies without access to the private repository.

Verify the copies from the RSpice root. This check works offline.

```sh
python tools/cloud/sync_vendored_client.py --check
```

Make changes in RSpice-Cloud, including edits to the four crate READMEs.
The API integration tests live there. To replace the local copies and
refresh the manifest, supply the root of a clean checkout whose `origin`
points to `JaimeHW/RSpice-Cloud`.

```sh
python tools/cloud/sync_vendored_client.py --source /path/to/RSpice-Cloud
```
