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
  downloads stream in small chunks.

`ClientConfig::production` accepts only HTTPS, with separate origins for the
API and for file storage, and uses the system's proxy.
`ClientConfig::loopback_development` accepts plain HTTP on this machine only.

Native builds use `reqwest` with `tokio`. The browser build uses the browser's
own fetch, and `XMLHttpRequest` for uploads, because only that one reports how
much has been sent. Everything above the transport is shared.

## Publishing a page

1. For the description and for each part: `create_artifact_upload_idempotent`
   with the kind `PublicationFile`, `upload_artifact`, then
   `complete_artifact_upload`. Unfinished and unused uploads are deleted after a
   day.
2. `publish` with the file IDs. It answers with the page and the number of the
   version. After a lost connection, send the same request with the same key:
   it tells what happened, and publishes only if it had not.

`CloudError::Problem` holds the server's `ProblemDetails`. Its `title` and `detail`
can be shown as they are, and `code()` names the cases an app answers in its
own way, such as a newer version from another computer.

```text
cargo test -p rspice-cloud-client
```

See [LICENSE](../../LICENSE).
