/** Delay before reopening an event stream the device refused. */
export const RECONNECT_MS = 2_000;
/** The device sends every second; a stream silent for this long is dead. */
export const SILENCE_MS = 15_000;

type Handlers = {
  onOpen: () => void;
  /** `refused`: the stream is reopened here; otherwise the browser retries it. */
  onDrop: (refused: boolean) => void;
  onEvent: (data: string) => void;
};

/**
 * Keeps an event stream open until the returned function is called. The browser
 * retries a dropped connection, but not a refused one (503: both streams taken, or
 * low memory), and never notices a device that vanished without closing it (WiFi
 * lost, power cut). Both are reopened here.
 */
export function openEventStream(
  url: string,
  event: string,
  { onOpen, onDrop, onEvent }: Handlers,
): () => void {
  let source: EventSource;
  let timer: ReturnType<typeof setTimeout> | undefined;
  const reopenIn = (ms: number, before?: () => void) => {
    clearTimeout(timer);
    timer = setTimeout(() => {
      before?.();
      source.close();
      connect();
    }, ms);
  };
  const watch = () => reopenIn(SILENCE_MS, () => onDrop(true));
  const connect = () => {
    const events = new EventSource(url);
    source = events;
    watch();
    events.onopen = () => {
      watch();
      onOpen();
    };
    events.onerror = () => {
      const refused = events.readyState === EventSource.CLOSED;
      if (refused) reopenIn(RECONNECT_MS);
      onDrop(refused);
    };
    events.addEventListener(event, ({ data }) => {
      watch();
      onEvent(data);
    });
  };
  connect();
  return () => {
    clearTimeout(timer);
    source.close();
  };
}
