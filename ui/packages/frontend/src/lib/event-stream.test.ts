import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { openEventStream, RECONNECT_MS, SILENCE_MS } from "./event-stream";

/** Stands in for the browser's EventSource: tests drive it by hand. */
class FakeEventSource {
  static readonly CLOSED = 2;
  static instances: FakeEventSource[] = [];
  readyState = 0;
  onopen: (() => void) | null = null;
  onerror: (() => void) | null = null;
  private listener: ((event: { data: string }) => void) | undefined;

  constructor(readonly url: string) {
    FakeEventSource.instances.push(this);
  }

  addEventListener(_: string, listener: (event: { data: string }) => void) {
    this.listener = listener;
  }

  send(data: string) {
    this.listener?.({ data });
  }

  fail(readyState: number) {
    this.readyState = readyState;
    this.onerror?.();
  }

  close() {
    this.readyState = FakeEventSource.CLOSED;
  }
}

const streams = FakeEventSource.instances;
const handlers = { onOpen: vi.fn(), onDrop: vi.fn(), onEvent: vi.fn() };
let close: () => void;

beforeEach(() => {
  vi.useFakeTimers();
  vi.clearAllMocks();
  vi.stubGlobal("EventSource", FakeEventSource);
  streams.length = 0;
  close = openEventStream("/events", "new_temps", handlers);
});

afterEach(() => {
  close();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("openEventStream", () => {
  it("reopens a refused stream until the device accepts it", () => {
    streams[0].fail(FakeEventSource.CLOSED);
    expect(handlers.onDrop).toHaveBeenLastCalledWith(true);
    vi.advanceTimersByTime(RECONNECT_MS);
    streams[1].fail(FakeEventSource.CLOSED);
    vi.advanceTimersByTime(RECONNECT_MS);
    expect(streams).toHaveLength(3);
    streams[2].send("1");
    expect(handlers.onEvent).toHaveBeenLastCalledWith("1");
  });

  it("reopens a stream that went silent without an error", () => {
    streams[0].send("1");
    vi.advanceTimersByTime(SILENCE_MS);
    expect(handlers.onDrop).toHaveBeenLastCalledWith(true);
    expect(streams[0].readyState).toBe(FakeEventSource.CLOSED);
    expect(streams).toHaveLength(2);
  });

  it("keeps a stream that sends", () => {
    for (let i = 0; i < 60; i++) {
      vi.advanceTimersByTime(1000);
      streams[0].send("1");
    }
    expect(streams).toHaveLength(1);
    expect(handlers.onDrop).not.toHaveBeenCalled();
  });

  it("leaves a dropped connection to the browser at first", () => {
    streams[0].fail(0);
    expect(handlers.onDrop).toHaveBeenLastCalledWith(false);
    vi.advanceTimersByTime(RECONNECT_MS);
    expect(streams).toHaveLength(1);
  });

  it("does not reopen after it was closed", () => {
    streams[0].fail(FakeEventSource.CLOSED);
    close();
    vi.advanceTimersByTime(SILENCE_MS * 2);
    expect(streams).toHaveLength(1);
  });
});
