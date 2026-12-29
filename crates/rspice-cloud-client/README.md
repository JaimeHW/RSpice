# rspice-cloud-client

The HTTP client for RSpice Cloud, for native Rust programs and for the browser.
It sits on [`rspice-cloud-contract`](../rspice-cloud-contract) and re-exports it
as `contract`, so the types on the wire have one definition.

It does not:

- keep credentials: `BearerToken` borrows the token for one request;
- repeat a request that changes something: the caller owns the
  `IdempotencyKey` and decides when to send the same command again;
- follow redirects;
- read a body without a limit: `ClientConfig` sets the largest response, and
  file transfers stream in small chunks.

`ClientConfig::production` accepts only HTTPS, with separate origins for the
API and for file storage, and uses the system's proxy.
`ClientConfig::loopback_development` accepts plain HTTP on this machine only.

Native builds use `reqwest` with `tokio`. The browser build uses the browser's
own fetch. Everything above the transport is shared.

```text
cargo test -p rspice-cloud-client
```

See [LICENSE](../../LICENSE).
