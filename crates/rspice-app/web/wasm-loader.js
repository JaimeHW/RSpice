// The client owns module loading in both source-tree and immutable releases.
// Release assembly compresses bytes; it does not rewrite executable source.
export async function loadWasm(moduleUrl, download) {
  const compressed = moduleUrl.pathname.endsWith(".wasm.gz");
  if (!compressed && !download) {
    return moduleUrl;
  }
  const response = await fetch(moduleUrl);
  if (!response.ok || !response.body) {
    const name = compressed ? "compressed RSpice module" : "RSpice module";
    throw new Error(`Failed to fetch ${name} (${response.status}).`);
  }

  let stream = response.body;
  if (download) {
    // Count the delivered bytes before inflating the release archive. For HTTP
    // content encodings, fetch decodes the body but leaves its encoded length.
    const length = response.headers.has("Content-Encoding")
      ? null : Number(response.headers.get("Content-Length"));
    const total = Number.isSafeInteger(length) && length > 0 ? length : null;
    let received = 0;
    stream = stream.pipeThrough(new TransformStream({
      transform(chunk, controller) {
        received += chunk.byteLength;
        download.onProgress(received, total);
        controller.enqueue(chunk);
      },
      flush() {
        download.onComplete();
      },
    }));
  }
  if (!compressed) {
    // wasm-bindgen can still compile development builds as they stream in.
    return new Response(stream, { headers: response.headers });
  }
  stream = stream.pipeThrough(new DecompressionStream("gzip"));
  return new Response(stream).arrayBuffer();
}
