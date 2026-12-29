# rspice-cloud-domain

What the parts of RSpice Cloud agree on below the HTTP contract: the names of
paid features, page visibility and run states, the digests that identify a
saved circuit version (`revision_content_digest`) and a simulation request
(`simulation_request_digest`), and the record of how a run was carried out
(`SimulationExecutionManifest`).

It has no database, HTTP, async runtime or platform dependency.

Changing the bytes a digest covers changes which versions and runs count as the
same, so each digest carries a version number.

```text
cargo test -p rspice-cloud-domain
```

See [LICENSE](../../LICENSE).
