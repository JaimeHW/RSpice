// Answers the addresses of a preview, which are all below this worker's scope.
// What a page holds stays in the memory of the RSpice that shows it, so every
// answer comes from there and nothing is kept here.

/** How long RSpice may take for an answer, in milliseconds. */
const PATIENCE = 20_000;

self.addEventListener("install", () => self.skipWaiting());
self.addEventListener("activate", (event) => event.waitUntil(self.clients.claim()));

/** What `client` has at `path`: its headers and its bytes, or nothing. */
function ask(client, path) {
  return new Promise((resolve) => {
    const { port1, port2 } = new MessageChannel();
    const late = setTimeout(() => resolve(null), PATIENCE);
    port1.onmessage = ({ data }) => {
      clearTimeout(late);
      port1.close();
      resolve(data);
    };
    client.postMessage({ preview: path }, [port2]);
  });
}

async function answer(path) {
  const windows = await self.clients.matchAll({ includeUncontrolled: true, type: "window" });
  // The page in the frame is a window here too, and it has no answers.
  const others = windows.filter((window) => !window.url.startsWith(self.registration.scope));
  const answers = await Promise.all(others.map((window) => ask(window, path)));
  const found = answers.find(Boolean);
  return found
    ? new Response(found.body, { headers: found.headers })
    : new Response(null, { status: 404 });
}

self.addEventListener("fetch", (event) => {
  event.respondWith(answer(new URL(event.request.url).pathname));
});
