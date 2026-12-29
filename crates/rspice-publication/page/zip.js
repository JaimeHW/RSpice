// A ZIP archive, written in pieces so that no file has to be in memory whole.
// A page is far smaller than the 4 GB that the plain format can hold.

const TABLE = Uint32Array.from({ length: 256 }, (_, n) => {
  let c = n;
  for (let k = 0; k < 8; k++) c = c & 1 ? (c >>> 1) ^ 0xedb88320 : c >>> 1;
  return c;
});

function crc32(crc, bytes) {
  for (let i = 0; i < bytes.length; i++) crc = (crc >>> 8) ^ TABLE[(crc ^ bytes[i]) & 255];
  return crc;
}

/** Numbers of 2 or 4 bytes, lowest byte first: [[size, value], …] */
function fields(...list) {
  const view = new DataView(new ArrayBuffer(list.reduce((sum, [size]) => sum + size, 0)));
  let at = 0;
  for (const [size, value] of list) {
    if (size === 2) view.setUint16(at, value, true);
    else view.setUint32(at, value, true);
    at += size;
  }
  return view.buffer;
}

/** Names are UTF-8. */
const FLAGS = 0x0800;
const DEFLATE = 8;
const VERSION = 20;

/**
 * An archive of `files`: { name, make }, where `make` gives a Blob. They are
 * made one after the other, so each one can be freed before the next.
 */
export async function zip(files, date = new Date()) {
  const time = (date.getHours() << 11) | (date.getMinutes() << 5) | (date.getSeconds() >> 1);
  const day = ((date.getFullYear() - 1980) << 9) | ((date.getMonth() + 1) << 5) | date.getDate();
  const out = [];
  const index = [];
  let at = 0;
  for (const { name, make } of files) {
    const file = await make();
    const bytes = new TextEncoder().encode(name);
    let crc = -1;
    const count = new TransformStream({
      transform(chunk, next) {
        crc = crc32(crc, chunk);
        next.enqueue(chunk);
      },
    });
    const packed = await new Response(file.stream().pipeThrough(count).pipeThrough(new CompressionStream('deflate-raw'))).blob();
    const shared = [
      [2, VERSION], [2, FLAGS], [2, DEFLATE], [2, time], [2, day],
      [4, ~crc >>> 0], [4, packed.size], [4, file.size], [2, bytes.length], [2, 0],
    ];
    const head = fields([4, 0x04034b50], ...shared);
    out.push(head, bytes, packed);
    index.push(fields([4, 0x02014b50], [2, VERSION], ...shared, [2, 0], [2, 0], [2, 0], [4, 0], [4, at]), bytes);
    at += head.byteLength + bytes.length + packed.size;
  }
  const size = index.reduce((sum, piece) => sum + piece.byteLength, 0);
  const end = fields([4, 0x06054b50], [2, 0], [2, 0], [2, files.length], [2, files.length], [4, size], [4, at], [2, 0]);
  return new Blob([...out, ...index, end], { type: 'application/zip' });
}
