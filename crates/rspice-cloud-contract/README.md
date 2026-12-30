# rspice-cloud-contract

The RSpice Cloud HTTP contract as Rust types. The API writes these types and
every client reads the same ones: accounts and their paid features, circuits
and their saved versions, files, simulation runs, published pages and live
sessions. Errors are problem details (`ProblemDetails`), and lists come in
pages (`Page<T>`).

It adds no machinery: no HTTP client, database, async runtime or credential
handling.

A live session runs over a WebSocket with the `LIVE_SESSION_PROTOCOL`
subprotocol. The first byte of a message is a `LiveFrameClass`. By that byte
alone the server decides who may send the message and who gets it. It never
reads the content, which `rspice-cloud-live` describes.

```text
cargo test -p rspice-cloud-contract
```

See [LICENSE](../../LICENSE).
