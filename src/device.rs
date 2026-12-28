//! One field device's worth of HART: the commands it answers, and the
//! two status bytes every answer opens with. Command numbers are sixteen
//! bits because `WirelessHART` carries them so; the wired frame carries the
//! low byte.
//!
//! Command 0 identifies the device, command 1 reads its primary variable,
//! and two device-specific commands carry a Stream: 130 writes it a fragment
//! at a time, 131 reads it back the same way. That is how a HART device
//! takes something larger than a frame — configuration, a totaliser log —
//! and it is what a Location sends.

use std::sync::Mutex;
use xcore::lock::Locked;

use transport::error::{Result, TransportError, protocol_error};
use transport::fragmented::{self, Named, Reassembly};

use crate::frame::Address;

/// Read unique identifier.
pub const IDENTIFY: u16 = 0;
/// Read primary variable.
pub const READ_PRIMARY_VARIABLE: u16 = 1;
/// Write one fragment of a Stream (`transport::fragmented`).
pub const WRITE_STREAM: u16 = 130;
/// Read one fragment of a Stream: its index, answered with the fragment.
pub const READ_STREAM: u16 = 131;

/// The most a fragment holds on the wire: the frame's data less, on the way
/// back, the two status bytes.
pub const MAX_FRAGMENT: usize = 253;

/// The response codes a device answers with in the first status byte.
pub const OK: u8 = 0;
const INVALID_SELECTION: u8 = 2;
const TOO_FEW_BYTES: u8 = 5;
pub const NOT_IMPLEMENTED: u8 = 64;

/// What command 0 says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub manufacturer: u8,
    pub device_type: u8,
    pub device_id: u32,
}

impl Identity {
    /// The long-frame address this identity answers to.
    #[must_use]
    pub const fn address(&self) -> Address {
        Address::Long {
            manufacturer: self.manufacturer,
            device_type: self.device_type,
            device_id: self.device_id,
        }
    }

    /// The twelve bytes command 0 answers with: the 254 that says
    /// "expanded", the manufacturer, the device type, five preambles, the
    /// revisions, the flags and the device identifier.
    #[must_use]
    pub fn identify(&self) -> Vec<u8> {
        let mut out = vec![254, self.manufacturer, self.device_type, 5, 5, 1, 1, 1, 0];
        out.extend_from_slice(&self.device_id.to_be_bytes()[1..]);
        out
    }

    /// The identity a command 0 answer names.
    ///
    /// # Errors
    /// An answer shorter than twelve bytes or not opening with 254.
    pub fn from_identify(data: &[u8]) -> Result<Self> {
        // The device identifier is the answer's tenth to twelfth bytes.
        let answer = data.first_chunk::<12>();
        let Some(&[254, manufacturer, device_type, .., high, middle, low]) = answer else {
            return Err(protocol_error("not a command 0 answer"));
        };
        Ok(Self {
            manufacturer,
            device_type,
            device_id: u32::from_be_bytes([0, high, middle, low]),
        })
    }
}

/// The Stream a device holds, and what its fragments name it by.
#[derive(Debug, Default)]
struct Held {
    bytes: Vec<u8>,
    named: Named,
}

impl Held {
    fn of(bytes: Vec<u8>) -> Result<Self> {
        let named = Named::of(&bytes)?;
        Ok(Self { bytes, named })
    }
}

/// A field device: an identity, a polling address, a primary variable and
/// the Stream it holds.
#[derive(Debug)]
pub struct Device {
    identity: Identity,
    polling: u8,
    units: u8,
    primary_variable: f32,
    fragment: usize,
    held: Mutex<Held>,
    arriving: Mutex<Reassembly>,
}

impl Device {
    /// A device at polling address 0, reading 20.0 in units code 6 (psi),
    /// answering reads in fragments of [`MAX_FRAGMENT`].
    #[must_use]
    pub fn new(identity: Identity) -> Self {
        Self {
            identity,
            polling: 0,
            units: 6,
            primary_variable: 20.0,
            fragment: MAX_FRAGMENT,
            held: Mutex::new(Held::default()),
            arriving: Mutex::new(Reassembly::new()),
        }
    }

    #[must_use]
    pub const fn at_polling_address(mut self, polling: u8) -> Self {
        self.polling = polling & 0x3f;
        self
    }

    #[must_use]
    pub const fn measuring(mut self, units: u8, value: f32) -> Self {
        self.units = units;
        self.primary_variable = value;
        self
    }

    /// Answer command 131 with fragments of at most `room` octets — the wire's
    /// frame allows [`MAX_FRAGMENT`], a radio's payload less.
    #[must_use]
    pub const fn answering_within(mut self, room: usize) -> Self {
        self.fragment = room;
        self
    }

    #[must_use]
    pub const fn identity(&self) -> &Identity {
        &self.identity
    }

    /// Whether a frame at `address` is for this device.
    #[must_use]
    pub fn answers_to(&self, address: &Address) -> bool {
        match address {
            Address::Short(polling) => *polling == self.polling,
            Address::Long { .. } => *address == self.identity.address(),
        }
    }

    /// The Stream the device holds, as the last complete write left it.
    #[must_use]
    pub fn held(&self) -> Vec<u8> {
        self.held.locked().bytes.clone()
    }

    /// Command 1's answer: the units code and the value as a float.
    #[must_use]
    fn primary_variable(&self) -> Vec<u8> {
        [&[self.units][..], &self.primary_variable.to_be_bytes()].concat()
    }

    /// The answer to `command` with `data`: two status bytes, then the
    /// command's data where the code is [`OK`].
    #[must_use]
    pub fn answer(&self, command: u16, data: &[u8]) -> Vec<u8> {
        let (code, body) = match command {
            IDENTIFY => (OK, self.identity.identify()),
            READ_PRIMARY_VARIABLE => (OK, self.primary_variable()),
            WRITE_STREAM => (self.write(data), Vec::new()),
            READ_STREAM => self.read(data),
            _ => (NOT_IMPLEMENTED, Vec::new()),
        };
        [&[code, 0][..], &body].concat()
    }

    fn write(&self, data: &[u8]) -> u8 {
        if data.len() < fragmented::HEADER {
            return TOO_FEW_BYTES;
        }
        let whole = self.arriving.locked().take(data);
        // A fragment that is not the one due is refused, and the master
        // writes the Stream again.
        match whole.and_then(|whole| whole.map(Held::of).transpose()) {
            Ok(None) => OK,
            Ok(Some(complete)) => {
                *self.held.locked() = complete;
                OK
            }
            Err(_) => INVALID_SELECTION,
        }
    }

    fn read(&self, data: &[u8]) -> (u8, Vec<u8>) {
        let Some(&index) = data.as_array::<4>() else {
            return (TOO_FEW_BYTES, Vec::new());
        };
        // The Stream read where it is held, not copied for each fragment.
        let held = self.held.locked();
        held.named
            .fragment(&held.bytes, self.fragment, u32::from_be_bytes(index))
            .map_or_else(
                || (INVALID_SELECTION, Vec::new()),
                |fragment| (OK, fragment),
            )
    }
}

/// The data past an answer's two status bytes.
///
/// # Errors
/// An answer without its status bytes, or a response code that is not
/// [`OK`] — a device that refused is not a device to ask again.
pub fn answered(response: &[u8]) -> Result<&[u8]> {
    match response {
        [OK, _, data @ ..] => Ok(data),
        [code, ..] => Err(protocol_error(format!(
            "the device answered with response code {code}"
        ))),
        [] => Err(protocol_error("an answer without its status bytes")),
    }
}

/// `bytes` as the command 130 requests that write it, each a fragment of at
/// most `room` octets. An empty Stream is one request.
///
/// # Errors
/// More bytes than a fragment's length says.
pub fn write_requests(bytes: &[u8], room: usize) -> Result<impl Iterator<Item = Vec<u8>>> {
    fragmented::fragments(bytes, room.min(MAX_FRAGMENT))
}

/// The Stream a device holds, whole, a fragment for each command 131
/// request `ask` puts to it and takes the answer's data of.
///
/// # Errors
/// As `ask`, or fragments that are not one Stream's. Once the first
/// fragment came each is worth asking again: another Stream was written
/// meanwhile, or the device went out of reach.
pub fn read_back(mut ask: impl FnMut(&[u8]) -> Result<Vec<u8>>) -> Result<Vec<u8>> {
    let mut arriving = Reassembly::new();
    let mut fragment = ask(&0u32.to_be_bytes())?;
    for next in 1..=u32::MAX {
        let again = |why: TransportError| TransportError::retryable(why.message);
        if let Some(whole) = arriving.take(&fragment).map_err(again)? {
            return Ok(whole);
        }
        fragment = ask(&next.to_be_bytes()).map_err(again)?;
    }
    Err(protocol_error("a Stream that never ends"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    fn device() -> Device {
        Device::new(Identity {
            manufacturer: 0x26,
            device_type: 0xe5,
            device_id: 0x0a_1b2c,
        })
    }

    #[test]
    fn command_zero_identifies_and_command_one_reads_the_variable() {
        let device = device().measuring(12, 4.5);
        let zero = device.answer(IDENTIFY, &[]);
        assert_eq!(&zero[..2], &[OK, 0]);
        let identity = Identity::from_identify(answered(&zero).expect("ok")).expect("id");
        assert_eq!(&identity, device.identity());
        assert!(device.answers_to(&identity.address()));
        assert!(device.answers_to(&Address::Short(0)));
        assert!(!device.answers_to(&Address::Short(1)));
        let pv = device.answer(READ_PRIMARY_VARIABLE, &[]);
        assert_eq!(answered(&pv).expect("ok"), [12, 0x40, 0x90, 0, 0]);
        assert_eq!(device.answer(77, &[])[0], NOT_IMPLEMENTED);
        assert_matches!(answered(&[NOT_IMPLEMENTED, 0]), Err(_));
        assert_matches!(answered(&[]), Err(_));
        assert_matches!(Identity::from_identify(&[1, 2, 3]), Err(_));
    }

    #[test]
    fn a_stream_is_written_in_fragments_and_read_back_in_fragments() {
        let device = device().answering_within(fragmented::HEADER + 4);
        let stream: Vec<u8> = (0..10).collect();
        let written = |bytes: &[u8]| {
            write_requests(bytes, fragmented::HEADER + 3)
                .expect("named")
                .collect::<Vec<_>>()
        };
        let requests = written(&stream);
        assert_eq!(requests.len(), 4);
        for request in &requests {
            assert_eq!(device.answer(WRITE_STREAM, request), [OK, 0]);
        }
        assert_eq!(device.held(), stream);
        let ask = |index: &[u8]| answered(&device.answer(READ_STREAM, index)).map(<[u8]>::to_vec);
        assert_eq!(read_back(ask).expect("read"), stream);
        assert_eq!(
            device.answer(READ_STREAM, &3u32.to_be_bytes())[0],
            INVALID_SELECTION
        );
        assert_eq!(device.answer(READ_STREAM, &[1])[0], TOO_FEW_BYTES);
        assert_eq!(device.answer(WRITE_STREAM, &[])[0], TOO_FEW_BYTES);
        // Another Stream written as it is read back: neither, and asked again.
        let error = read_back(|index| {
            let answer = ask(index);
            for request in written(b"another Stream") {
                assert_eq!(device.answer(WRITE_STREAM, &request)[0], OK);
            }
            answer
        });
        assert!(error.expect_err("two Streams").retryable);
    }

    #[test]
    fn a_write_with_a_fragment_lost_or_repeated_leaves_what_was_held() {
        let device = device();
        let requests: Vec<_> = write_requests(&[7; 30], fragmented::HEADER + 10)
            .expect("named")
            .collect();
        for came in [[0, 2], [0, 0], [0, 1]] {
            let answers = came.map(|at| device.answer(WRITE_STREAM, &requests[at])[0]);
            let last = if came == [0, 2] {
                INVALID_SELECTION
            } else {
                OK
            };
            assert_eq!(answers, [OK, last], "{came:?}");
            assert_eq!(device.held(), [] as [u8; 0]);
        }
        assert_eq!(
            device.answer(WRITE_STREAM, &requests[1])[0],
            INVALID_SELECTION
        );
        assert_eq!(
            device.answer(WRITE_STREAM, &requests[2])[0],
            INVALID_SELECTION
        );
        assert_eq!(device.held(), [] as [u8; 0], "the end alone is no Stream");
    }
}
