// The files of the page. Each one is loaded once, when something needs it.

/** Bytes of numbers to keep. A telephone has less room than a workstation. */
const KEEP = (navigator.deviceMemory ?? 8) <= 4 ? 64e6 : 256e6;
/** A file that was drawn from this recently is never dropped, in milliseconds. */
const RECENT = 10_000;

export class Store {
  #base;
  #files;
  #loading = new Map();
  #numbers = new Map();

  constructor(base, files) {
    this.#base = base;
    this.#files = files;
  }

  address(index) {
    return `${this.#base}/f/${index}`;
  }

  /** Bytes of a file after unpacking. */
  size(index) {
    return this.#files[index].size;
  }

  /** A file, once. One that failed is asked for again. */
  #load(index, read) {
    let promise = this.#loading.get(index);
    if (!promise) {
      promise = fetch(this.address(index))
        .then((response) => {
          if (!response.ok) throw new Error(`file ${index}: ${response.status}`);
          return read(response);
        })
        .catch((error) => {
          this.#loading.delete(index);
          throw error;
        });
      this.#loading.set(index, promise);
    }
    return promise;
  }

  json(index) {
    return this.#load(index, (response) => response.json());
  }

  text(index) {
    return this.#load(index, (response) => response.text());
  }

  /** The bytes as they are. Not kept, because they go straight into a download. */
  async blob(index) {
    const response = await fetch(this.address(index));
    if (!response.ok) throw new Error(`file ${index}: ${response.status}`);
    return response.blob();
  }

  /** The bytes of a file of numbers, if they are here. */
  numbers(index) {
    const file = this.#numbers.get(index);
    if (!file) return null;
    file.used = performance.now();
    return file.bytes;
  }

  /** Loads a file of numbers. */
  loadNumbers(index) {
    const file = this.#numbers.get(index);
    if (file) return Promise.resolve(file.bytes);
    return this.#load(index, async (response) => {
      const bytes = await response.arrayBuffer();
      this.#loading.delete(index);
      this.#numbers.set(index, { bytes, used: performance.now() });
      this.#tidy();
      return bytes;
    });
  }

  #tidy() {
    let held = 0;
    for (const { bytes } of this.#numbers.values()) held += bytes.byteLength;
    if (held <= KEEP) return;
    const old = performance.now() - RECENT;
    for (const [index, file] of [...this.#numbers].sort((a, b) => a[1].used - b[1].used)) {
      if (held <= KEEP || file.used > old) return;
      this.#numbers.delete(index);
      held -= file.bytes.byteLength;
    }
  }
}
