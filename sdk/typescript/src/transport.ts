import { spawn as spawnProcess, type ChildProcess } from "node:child_process";
import { lookup } from "node:dns/promises";
import { statSync } from "node:fs";
import { win32 } from "node:path";

import { StewpotError, TransportError } from "./errors.js";

/**
 * A message pipe to the core. Each message is one JSON-RPC object as text; the
 * transport does its own framing (newlines on stdio, frames on WebSocket).
 */
export interface Transport {
  send(message: string): void;
  /** Register the receiver. Called once, before any message arrives. */
  start(handlers: { message(text: string): void; close(error?: Error): void }): void;
  close(): Promise<void>;
}

/**
 * Where a program named without a folder is. Windows looks in the current folder first, which may be a project that
 * brings a `stewpot.exe` of its own, so there only the absolute folders of PATH count.
 */
export function programPath(name: string, path: string, isFile: (p: string) => boolean): string {
  if (/[\\/:]/.test(name)) return name;
  const file = win32.extname(name) ? name : `${name}.exe`;
  const folders = path.split(";").map((f) => f.replace(/"/g, "")).filter((f) => /^([A-Za-z]:[\\/]|\\\\)/.test(f));
  const found = folders.map((f) => win32.join(f, file)).find(isFile);
  if (!found) throw new TransportError(`could not run the core: ${file} is in no folder of PATH`);
  return found;
}

const isFile = (p: string): boolean => statSync(p, { throwIfNoEntry: false })?.isFile() ?? false;

/** Splits a byte stream into newline-delimited messages. */
export class LineSplitter {
  private buffer = "";

  /** Feed a chunk and return the complete, non-empty lines it finished. */
  push(chunk: string): string[] {
    this.buffer += chunk;
    const lines = this.buffer.split("\n");
    this.buffer = lines.pop() ?? "";
    return lines.map((l) => l.replace(/\r$/, "")).filter((l) => l.trim().length > 0);
  }
}

/** Options for {@link StdioTransport.spawn}. */
export interface StdioSpawnOptions {
  binary: string;
  args: string[];
  /** The complete environment of the child. Nothing else is inherited (CSEC-15). */
  env: Record<string, string>;
  stderr?: "inherit" | "ignore" | "pipe";
  cwd?: string;
}

/** The core as a child process speaking newline-delimited JSON-RPC on stdio. */
export class StdioTransport implements Transport {
  private handlers?: { message(text: string): void; close(error?: Error): void };
  private closed = false;
  private readonly early: Array<() => void> = [];

  private constructor(readonly child: ChildProcess) {
    const split = new LineSplitter();
    child.stdout!.setEncoding("utf8");
    child.stdout!.on("data", (chunk: string) => {
      for (const line of split.push(chunk)) this.dispatch(() => this.handlers!.message(line));
    });
    child.on("error", (err) => this.finish(new TransportError(`could not run the core: ${err.message}`)));
    child.on("exit", (code, signal) =>
      this.finish(
        this.closed ? undefined : new TransportError(`the core exited (${signal ?? `code ${code}`})`),
      ),
    );
    child.stdin!.on("error", () => {
      /* reported through exit */
    });
  }

  /** Spawn the core over a private pipe. */
  static spawn(opts: StdioSpawnOptions): StdioTransport {
    const program = process.platform === "win32" ? programPath(opts.binary, process.env.PATH ?? "", isFile) : opts.binary;
    const child = spawnProcess(program, opts.args, {
      env: opts.env,
      cwd: opts.cwd,
      stdio: ["pipe", "pipe", opts.stderr ?? "inherit"],
      windowsHide: true,
    });
    return new StdioTransport(child);
  }

  private dispatch(fn: () => void): void {
    if (this.handlers) fn();
    else this.early.push(fn);
  }

  private finish(error?: Error): void {
    this.dispatch(() => this.handlers!.close(error));
  }

  start(handlers: { message(text: string): void; close(error?: Error): void }): void {
    this.handlers = handlers;
    for (const fn of this.early.splice(0)) fn();
  }

  send(message: string): void {
    if (this.closed || !this.child.stdin?.writable) throw new TransportError("the core is not running");
    this.child.stdin.write(message + "\n");
  }

  async close(): Promise<void> {
    if (this.closed) return;
    this.closed = true;
    const child = this.child;
    if (child.exitCode !== null || child.signalCode !== null) return;
    const exited = new Promise<void>((resolve) => child.once("exit", () => resolve()));
    child.stdin?.end();
    const kill = setTimeout(() => child.kill("SIGTERM"), 2000);
    const hardKill = setTimeout(() => child.kill("SIGKILL"), 5000);
    await exited;
    clearTimeout(kill);
    clearTimeout(hardKill);
  }
}

/** The subset of the WebSocket API this SDK uses: the browser API and `ws` both have it. */
interface WebSocketLike {
  readyState: number;
  send(data: string): void;
  close(code?: number): void;
  addEventListener(type: string, listener: (ev: any) => void): void;
}

/**
 * Refuse to send a token where others can read it: without TLS only to this computer.
 * @internal
 */
export async function checkAddress(url: string): Promise<void> {
  let u: URL;
  try {
    u = new URL(url);
  } catch {
    throw new StewpotError("invalid_params", `${url} is not an address like wss://pot.example.com:7341`);
  }
  if (u.protocol === "wss:") return;
  if (u.protocol !== "ws:") throw new StewpotError("invalid_params", `${url} must start with wss:// or ws://`);
  const host = u.hostname.replace(/^\[|\]$/g, "");
  const loopback = (a: string) => a === "::1" || a.startsWith("127.") || a.startsWith("::ffff:127.");
  if (host === "127.0.0.1" || host === "::1") return;
  // `localhost` can be made to point elsewhere.
  if (host === "localhost" && (await lookup(host, { all: true })).every((a) => loopback(a.address))) return;
  throw new StewpotError(
    "invalid_params",
    `${url} is not encrypted, so others on the way could take the token. Use wss://, or forward the port with ssh and use 127.0.0.1`,
  );
}

/** A WebSocket connection to a running core. */
export class WebSocketTransport implements Transport {
  private handlers?: { message(text: string): void; close(error?: Error): void };

  private constructor(private readonly socket: WebSocketLike) {}

  /**
   * Open a connection. Uses the global `WebSocket` when present, else the
   * optional `ws` package, which also sends the token as a bearer header. Without TLS it only
   * connects to this computer. `ca` is a PEM certificate to trust instead of the public
   * authorities; it needs the `ws` package.
   */
  static async open(url: string, token?: string, opts: { ca?: string } = {}): Promise<WebSocketTransport> {
    await checkAddress(url);
    const Global = (globalThis as any).WebSocket;
    let socket: WebSocketLike;
    if (typeof Global === "function" && !opts.ca) {
      socket = new Global(url);
    } else {
      const name = "ws";
      let mod: any;
      try {
        mod = await import(name);
      } catch {
        throw new StewpotError("invalid_request", `${opts.ca ? "a certificate of your own needs" : "no WebSocket implementation: install"} the optional \`ws\` package`);
      }
      const WS = mod.WebSocket ?? mod.default;
      socket = new WS(url, {
        rejectUnauthorized: true,
        handshakeTimeout: 20_000,
        ...(opts.ca ? { ca: opts.ca } : {}),
        ...(token ? { headers: { Authorization: `Bearer ${token}` } } : {}),
      });
    }
    await new Promise<void>((resolve, reject) => {
      socket.addEventListener("open", () => resolve());
      socket.addEventListener("error", (ev: any) => {
        const why = String(ev?.message || ev?.error?.message || "error");
        // What `ws` says when the token in the header is refused.
        if (/\b401\b/.test(why)) reject(new StewpotError("unauthenticated", "the token is not valid, or not any more"));
        else reject(new TransportError(`could not connect to ${url}: ${why}`));
      });
    });
    return new WebSocketTransport(socket);
  }

  start(handlers: { message(text: string): void; close(error?: Error): void }): void {
    this.handlers = handlers;
    this.socket.addEventListener("message", (ev: any) => {
      const data = ev.data;
      const text = typeof data === "string" ? data : Buffer.from(data as ArrayBuffer).toString("utf8");
      for (const line of text.split("\n")) if (line.trim()) this.handlers!.message(line);
    });
    this.socket.addEventListener("close", (ev: any) =>
      this.handlers!.close(ev?.code === 1000 ? undefined : new TransportError(`connection closed (${ev?.code})`)),
    );
  }

  send(message: string): void {
    if (this.socket.readyState !== 1) throw new TransportError("the connection is not open");
    this.socket.send(message);
  }

  async close(): Promise<void> {
    if (this.socket.readyState === 0 || this.socket.readyState === 1) {
      await new Promise<void>((resolve) => {
        // A dead link never confirms.
        const late = setTimeout(resolve, 2000);
        this.socket.addEventListener("close", () => {
          clearTimeout(late);
          resolve();
        });
        this.socket.close(1000);
      });
    }
  }
}
