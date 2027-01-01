# rspice-formats

Read and write engineering data for the application and CLI. Use this crate
for file encodings, [rspice-results](../rspice-results) for waveform
calculations and [rspice-output](../rspice-output) to publish files.

## Import a waveform

Select a decoder for the expected format and bound the source size before
reading it. Some readers also accept limits on decoded samples or expanded
archive contents. For example, read a one-port network and export its
samples as CSV without enabling any features.

```rust
use rspice_formats::{WaveformFormat, WaveformWriter, read_touchstone_bytes_with_limit};

let data = b"# Hz S RI R 50\n1000000 0.1 0\n2000000 0.2 0\n";
let network = read_touchstone_bytes_with_limit("load.s1p", data, 1000).unwrap();
let csv = WaveformWriter::new(WaveformFormat::Csv)
    .write_text(&network)
    .unwrap();
assert!(csv.starts_with("frequency,S11_RE,S11_IM\n"));
```

The [Touchstone reader](src/waveform_io/touchstone_reader.rs) accepts v1
and v2 S-parameters up to 64 ports and rejects mixed-mode data. CSV and TSV
export require identical sample coordinates. Export traces sampled on
different grids separately.

## Choose features

The default build also reads delimited tables, PSF ASCII, HSPICE waveforms
and measurement tables, MATLAB v4 and v5, and NumPy NPY and NPZ files.
Enable the following [Cargo features](Cargo.toml) as needed.

| Task | Features |
| --- | --- |
| Read SPICE RAW or QSPICE QRAW | `spice-raw` |
| Read HDF5 or MATLAB v7.3 | `hdf5` |
| Read Arrow IPC or Parquet | `columnar` |
| Import VCD events or export retained events | `result-digital` for import, `result-vcd` for export |
| Import FST events into retained results | `result-digital` and `fst` |
| Identify an import by extension and signature with [`identify_result_import_format`](src/result_import.rs) | `result-waveform` and `fst` |
| Export retained results | `result-csv` for reports, `result-waveform` for waveforms, `result-hdf5` for HDF5 |
| Save or restore [project history](src/project_results.rs) with [rspice-project](../rspice-project) | `project-results` |

## Native bundles

Enable `native-bundle` to exchange waveform data as `.rspiceresult` or
`.rspicedata`. Both ZIP formats contain `manifest.json` and `dataset.json`.
The manifest identifies the bundle kind and records the SHA-256 digest of
each dataset. A family can contain additional datasets in sweep or trial
order.

- [`encode_native_bundle(kind, &dataset, max_bytes)`](src/native_bundle/writer.rs)
  selects the dataset schema. Version 1 stores real or complex signals on a
  shared coordinate. Version 2 adds a coordinate unit, version 3 supports
  missing samples and version 4 preserves a `.STEP` point or Monte Carlo
  trial identity.
- [`read_native_bundle(bytes, kind, limits)`](src/native_bundle/reader.rs)
  returns the first dataset, its member identity, any further family members
  and the names of unread archive entries. `decode_native_bundle` returns
  only the first dataset. Supply `NativeBundleReadLimits` to bound archive
  expansion and numeric data.

## Tests

```sh
cargo test --locked -p rspice-formats
cargo test --locked -p rspice-formats --features result-digital,fst --lib
cargo test --locked -p rspice-formats --all-features
```

Licensed under the [RSpice License](../../LICENSE).
