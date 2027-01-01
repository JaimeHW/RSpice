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

## Saving a project

1. `save_project` with the digests and sizes of all files. Files over
   `MAX_ARTIFACT_BYTES` are cut into parts. The answer holds the new version, or
   the digests that the server does not have.
2. Upload these like the files of a page, with the kind `ProjectFile`, and call
   `save_project` again with the same request and key.
3. Repeat both steps until the version is saved. A second round is rare: it
   happens when another computer deletes a version with one of the files in
   between.

`get_project_version` answers with the files of a version, and
`download_artifact` with the address of each part. A part that is on this
computer already, with the same digest, needs no download. A file without parts
is empty.

A version can have a picture, the file with the role `Preview`. The lists name it
in `ProjectVersion::preview`, and `download_small_part` brings it.

`CloudError::Problem` holds the server's `ProblemDetails`. Its `title` and `detail`
can be shown as they are, and `code()` names the cases an app answers in its
own way, such as a newer version from another computer or a full account.

```text
cargo test -p rspice-cloud-client
```

See [LICENSE](../../LICENSE).
