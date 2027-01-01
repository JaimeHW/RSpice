# rspice-output

Publish files on a native filesystem without exposing a partial write.
The caller supplies the bytes. The crate stages them beside the destination
and replaces it once the write succeeds.

## Write one file

```rust
use rspice_output::{AtomicArtifactError, write_atomic};
use std::{io, path::Path};

fn save_gain(path: &Path) -> Result<(), AtomicArtifactError<io::Error>> {
    write_atomic(path, |writer| {
        writer.write_all(b"frequency_hz,gain_db\n1000,-3.01\n")
    })
}
```

A write error or cancellation leaves the previous file intact.
If `AtomicArtifactError::Commit` reports
`DestinationState::PublishedDurabilityUncertain`, the new file is already
visible but the directory sync failed.

For a seekable stream, use [`AtomicArtifactFile::prepare`](src/lib.rs) and
`commit`. To avoid replacing an existing file, call `prepare_for_commit`
then `commit_new`. This requires filesystem support for hard links.

The default `Durability::OnDisk` synchronizes the file and, where supported,
its directory entry. Use `write_atomic_when` with `Durability::WithSystem`
only for reproducible output. A power loss before the system writes the
data can lose both the new file and its predecessor.

## Publish related files

Create an [`AtomicArtifactSet`](src/set.rs), `stage` each file and `commit`.
Use `adopt_manifest` for a manifest that must be published last. The set
stages all files before replacing any, then replaces them one at a time.
Readers can see a mix of versions during commit.

- On `AtomicArtifactSetError::Commit`, check `RollbackOutcome`. If it is
  `Incomplete`, report the failures and preserve the retained snapshots.
- On `AtomicArtifactSetError::Finalize`, all files were published. Cleanup
  or directory synchronization failed.

## Save and recover

For project saves, enable `durable-file`. Pass the state returned by
[`observe_expected_content`](src/durable_file.rs) to `compare_exchange_bytes`.
A conflict means the destination changed. If publication is uncertain,
keep the recovery files named in the error.

After a crash, [`recover_stale_artifacts`](src/recovery.rs) examines one
directory up to `MAX_RECOVERY_ENTRIES`. It removes staging files only when
the writer is known to be gone. Inspect `retained_predecessors` in the
report. A snapshot may be the last copy of a result.

## Tests

```sh
cargo test --locked -p rspice-output
cargo test --locked -p rspice-output --features durable-file
```

The [transaction tests](src/transaction_properties.rs) inject failures at
different stages of publication. Dependent tests can enable `test-support`
to inspect staging files.

Licensed under the [RSpice License](../../LICENSE).
