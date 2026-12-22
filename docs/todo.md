# Open work

Ordered by value. Remove an item when it lands.

## Needs the bench

- xarxa (ADR 0008): ran on 2026-12-22 (`just bench`, OTA, watchdog, portal, absent MQTT broker). The early DHCP retry gives the address 3.3 s after a reset, 6 of 6 boots. Left: a connected MQTT broker, the home network off and on with two UI tabs open, and `minFreeHeap`/`minFreeStack` of `standard` and of `full` with a Bluetooth scale (`PACKETS_WITH_BLE` in `firmware/src/net/mod.rs`).
- Heap and stack with a Bluetooth scale connected (`full`, two home-network workers); the other images are in docs/firmware.md. Then move part of `full`'s main stack (22 KB never used without a scale) to the heap.
- Control-loop worst case with `system.timing_debug.enabled` during a BLE scale connect (a firmware upload: 50 ms, docs/firmware.md).
- TSIC on a machine: the bench ran 10 min plus an HTTP burst without a parity or framing error; confirm next to the heater and pump relays, and with a long cable. About one frame in 120 ends in an RMT `ReceiverError` (the log line names it); find the cause.
- DS18B20 on the bench: about 2 % of readings fail their CRC at idle (34 per 10 min over a 4 h soak, evenly spread; none were logged on 2026-10-23). Check the 4.7 kΩ pull-up and wire length, then the bit timing under the network load of the listener build.
- Fallback while brewing: the restart after the home network returns must wait for the shot (host-tested; on the bench only the idle case ran: down 2 min → portal, back → restart 55 s later, station only).

## Found on the bench, not fixed yet

- `firmware/vendor` waits for upstream. Drop `embassy-net` and `edge-nal-embassy` (unmodified copies) when they are released on xarxa, `net/http_socket.rs` when picoserve supports it (sammhicks/picoserve#124), and `xarxa` when it wakes a replaced waiter (embassy-rs/xarxa#48, #49) expires queued SYNs and retries a DISCOVER early (both not reported yet). embassy-rs takes no AI-written issues, PR texts or comments: write them yourself.
- xarxa has a DHCP server (`Iface::set_dhcpv4_server`): it could replace `edge-dhcp` and `portal::dhcp_task`.
- WiFi setup in the web UI: a "Connect to WiFi" card on the portal's home page with a network scan, instead of SSID and password under Configuration → System. Needs a scan endpoint.
- The MQTT session drops during a firmware upload (flash stalls) and reconnects after it.

## Features

- Rotary encoder (GPIO 3/4/5) as an optional feature: menu navigation on the display.
- Zero-crossing input (GPIO 18) for phase-controlled pump pressure profiling.
- Observability endpoints behind a feature: `/api/metrics` (heap, loop timing, WiFi, uptime), `/api/logs` (ring buffer).
- Shared API types with `ts-rs`: generate the UI's TypeScript types from `cc-api`.
- Bootloader rollback: build with an ESP-IDF bootloader that has rollback enabled; the firmware already confirms images at boot.
- ESP32-S3 and C6 boards: chip features exist in `firmware/Cargo.toml`, pins need a per-board table.
- Web UI: drop the remaining C++-era fields the firmware does not send; size budget once it moves to Svelte (agent-presets `stack/embedded-ui.md`).

## Display

- Desktop simulator (embedded-graphics-simulator) for interactive layout work next to the PNG contact sheet (`just screens`).
- Fonts: the image uses the smallest u8g2 glyph set per font (~16 KB). German/Spanish need `_tf`; if more languages come, generate one subset font from the used strings instead.
