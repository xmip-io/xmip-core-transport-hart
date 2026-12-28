# xmip-core-transport-hart

HART (Highway Addressable Remote Transducer), the field device protocol on the 4-20 mA loop: one command's data is one Stream. A Receive Location takes what the line carries, a burst-mode device's variable as it comes; a Send Location writes a Stream to a device in fragments, each of at most 253 bytes and carrying its number and the Stream's length and checksum, through the device-specific command 130 (`device::WRITE_STREAM`). Short and long frames with an XOR (exclusive or) checksum, commands 0 and 1, and the device's side of the fragmented Stream (`Device`, command 131 reading it back) are here; the wireless-hart technology rides on this crate's commands and device. A technology of [xmip-core-transport](https://github.com/xmip-io/xmip-core-transport).

A Location's address is its line: the serial port a HART modem is on, `/dev/ttyUSB0` or `COM3`, at 1200 baud through [xmip-core-transport-serial](https://github.com/xmip-io/xmip-core-transport-serial), each frame read by the length it says (`Frame::measure`); or `loopback`, the in-process multi-drop bus of the SDK (software development kit). Every Location naming one port on a node goes through that port, as every serial line does (`Configured::shared_by`). The root's service test writes through a serial port to a field device on a pseudo-terminal.

A device is a polling address, `0` to `63`, or a unique one, `26-e5-0a1b2c`, its manufacturer, device type and device identifier in hexadecimal. A target naming one, `hart://<line>/7`, read by `net::Target` in [xmip-core-library-net](https://github.com/xmip-io/xmip-core-library-net), wins over the Location's `device`. The origin URI carries what the frame knew: `hart://<line>/26-e5-0a1b2c?command=1&burst=true`, and a receive carries the device's address to the identity gates (`HART_ADDRESS`).

## Acknowledgement

Acceptance is at most once here. A receive takes what the line carries, a
burst-mode frame the device sends on its own, which nobody answers: it is off
the line as it is read, and nobody is left to tell how the receive cycle
ended. Each frame's data arrives whole.

## Security

- **The wire.** The host's, both ways: the loop the modem is wired to, or the in-process bus.
- **What it presents.** Nothing. A Location naming a `secret` is refused as the node starts.
- **Not spoken yet.** Nothing: HART's standard defines no protection of the loop and no proof of who the master is (open problem 278).

## Not built yet

- A Receive Location reading the Stream a device holds: the crate's own account says it does, and its receive takes only what the line carries; `HartTransport::read_stream` reads it back for the loopback alone.
- A line to a HART-IP gateway.

## The declaration

`src/declaration.rs` declares the settings below and the scheme `hart`, which `Configured` reads; the crate builds with its `declaration` feature alone, as the capability's guide says: [The declaration](https://github.com/xmip-io/xmip-core-transport/blob/main/doc/adding-a-transport.md#the-declaration). The default wait, `DEFAULT_TIMEOUT`, is declared there, the code takes it from there, and the crate's root names it. A Receive Location writes to no device, so it takes no `device`.

| setting | side | default | what it sets |
| --- | --- | --- | --- |
| `device` | send | required | the device written to, unless the target names another |
| `timeout` | both | 1 second | the wait for a device to answer, or on a quiet line |

## Verification

The included workflow is manual-only and calls the versioned shared workflow at
`xmip-io/.github@v1`.
