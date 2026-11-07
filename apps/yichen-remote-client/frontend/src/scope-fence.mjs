export class ScopeFence {
  #version = 0;
  retire() { this.#version += 1; }
  capture() { const version = this.#version; return () => this.#version === version; }
}
