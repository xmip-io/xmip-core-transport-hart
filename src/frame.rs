//! The HART frame as it travels the line: a run of preambles, a delimiter
//! that says who sent it and how it is addressed, a short or long address,
//! a command, a byte count, the data and an XOR checksum over everything
//! after the preambles.

use std::fmt;

use transport::error::{Result, protocol_error};

/// The byte a frame opens with: at least two of them, five by default.
const PREAMBLE: u8 = 0xff;
/// How many preambles a frame is sent with.
const PREAMBLES: usize = 5;
/// The fewest preambles a frame is read with.
const MIN_PREAMBLES: usize = 2;
/// The most preambles HART sends before a delimiter.
const MAX_PREAMBLES: usize = 20;
/// The most data one frame carries: the byte count is one byte.
pub const MAX_DATA: usize = 255;

/// The primary master's bit in the first address byte.
const PRIMARY_MASTER: u8 = 0x80;
/// The burst-mode bit in the first address byte.
const BURST: u8 = 0x40;
/// The long-frame bit in the delimiter.
const LONG_FRAME: u8 = 0x80;

/// Who sent the frame, and whether anyone asked for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A master's request: start of text.
    Stx,
    /// A field device's answer to one.
    Ack,
    /// A field device in burst mode, answering nobody.
    Back,
}

impl Kind {
    const fn bits(self) -> u8 {
        match self {
            Self::Stx => 0x02,
            Self::Ack => 0x06,
            Self::Back => 0x01,
        }
    }

    fn from_bits(bits: u8) -> Result<Self> {
        match bits & 0x07 {
            0x02 => Ok(Self::Stx),
            0x06 => Ok(Self::Ack),
            0x01 => Ok(Self::Back),
            other => Err(protocol_error(format!(
                "a delimiter HART does not use: {other:#04x}"
            ))),
        }
    }
}

/// Where a frame is going, or where it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Address {
    /// A polling address, 0 to 63, in the short frame.
    Short(u8),
    /// The unique address in the long frame: the manufacturer, the device
    /// type and the device identifier, which every HART 5 and later device
    /// answers to whatever its polling address.
    Long {
        manufacturer: u8,
        device_type: u8,
        device_id: u32,
    },
}

impl Address {
    /// `7` for a polling address, `26-e5-0a1b2c` for a unique one:
    /// manufacturer, device type and device identifier in hex.
    ///
    /// # Errors
    /// A polling address over 63, or hex that does not read.
    pub fn parse(text: &str) -> Result<Self> {
        let refused = |why: &dyn fmt::Display| {
            protocol_error(format!("{text:?} is not a HART address: {why}"))
        };
        let parts = "one part or three";
        let mut split = text.split('-');
        let (Some(first), second, third, None) =
            (split.next(), split.next(), split.next(), split.next())
        else {
            return Err(refused(&parts));
        };
        match (second, third) {
            (None, None) => {
                let polling: u8 = first.parse().map_err(|error| refused(&error))?;
                if polling > 63 {
                    return Err(protocol_error("a polling address over 63"));
                }
                Ok(Self::Short(polling))
            }
            (Some(device_type), Some(device_id)) => Ok(Self::Long {
                manufacturer: codec::hex::number(first).map_err(|error| refused(&error))?,
                device_type: codec::hex::number(device_type).map_err(|error| refused(&error))?,
                device_id: codec::hex::number(device_id).map_err(|error| refused(&error))?,
            }),
            _ => Err(refused(&parts)),
        }
    }

    const fn is_long(&self) -> bool {
        matches!(self, Self::Long { .. })
    }

    fn encode(&self, kind: Kind, out: &mut Vec<u8>) {
        let flags = PRIMARY_MASTER | if kind == Kind::Back { BURST } else { 0 };
        match self {
            Self::Short(polling) => out.push(flags | (polling & 0x3f)),
            Self::Long {
                manufacturer,
                device_type,
                device_id,
            } => {
                out.push(flags | (manufacturer & 0x3f));
                out.push(*device_type);
                out.extend_from_slice(&device_id.to_be_bytes()[1..]);
            }
        }
    }

    /// The address opening `bytes`, and the bytes after it.
    fn decode(bytes: &[u8], long: bool) -> Result<(Self, &[u8])> {
        let short = || protocol_error("a frame cut off inside its address");
        let (first, rest) = bytes.split_first().ok_or_else(short)?;
        if !long {
            return Ok((Self::Short(first & 0x3f), rest));
        }
        let ([device_type, id @ ..], rest) = rest.split_first_chunk::<4>().ok_or_else(short)?;
        let [high, middle, low] = *id;
        Ok((
            Self::Long {
                manufacturer: first & 0x3f,
                device_type: *device_type,
                device_id: u32::from_be_bytes([0, high, middle, low]),
            },
            rest,
        ))
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Short(polling) => write!(f, "{polling}"),
            Self::Long {
                manufacturer,
                device_type,
                device_id,
            } => write!(f, "{manufacturer:02x}-{device_type:02x}-{device_id:06x}"),
        }
    }
}

/// One frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub kind: Kind,
    pub address: Address,
    pub command: u8,
    pub data: Vec<u8>,
}

impl Frame {
    /// A frame, refusing more data than the byte count can say.
    ///
    /// # Errors
    /// Data over [`MAX_DATA`].
    pub fn new(kind: Kind, address: Address, command: u8, data: &[u8]) -> Result<Self> {
        carried(data)?;
        Ok(Self {
            kind,
            address,
            command,
            data: data.to_vec(),
        })
    }

    /// The frame as the line carries it, preambles first.
    ///
    /// # Errors
    /// Data over [`MAX_DATA`], which the byte count cannot say.
    pub fn encode(&self) -> Result<Vec<u8>> {
        written(self.kind, &self.address, self.command, &self.data)
    }

    /// The frame [`Frame::new`] makes of these parts as the line carries
    /// it, written from them without the frame.
    ///
    /// # Errors
    /// Data over [`MAX_DATA`].
    pub fn encoded(kind: Kind, address: &Address, command: u8, data: &[u8]) -> Result<Vec<u8>> {
        carried(data)?;
        written(kind, address, command, data)
    }

    /// How long the frame opening `read` is, once its bytes say: the rule a
    /// serial line reads HART by (the serial technology's `Framing::Measured`). The
    /// preambles run until the delimiter, which says how long the address
    /// is; the byte count after the command says the rest.
    ///
    /// # Errors
    /// Fewer than two preambles, more than HART ever sends, or a delimiter
    /// HART does not use.
    pub fn measure(read: &[u8]) -> Result<Option<usize>> {
        let preambles = read.iter().take_while(|b| **b == PREAMBLE).count();
        if preambles > MAX_PREAMBLES {
            return Err(protocol_error("more preambles than HART sends"));
        }
        let Some(&delimiter) = read.get(preambles) else {
            return Ok(None);
        };
        if preambles < MIN_PREAMBLES {
            return Err(protocol_error("fewer than two preambles"));
        }
        Kind::from_bits(delimiter)?;
        // The delimiter, the address and the command, then the byte count.
        let count_at = if delimiter & LONG_FRAME == 0 {
            1 + 1 + 1
        } else {
            1 + 5 + 1
        };
        let counted = read.get(preambles..).and_then(|frame| frame.get(count_at));
        // At most twenty preambles, eight bytes of header and a byte's
        // count of data: far below the top of a `usize`.
        Ok(counted.map(|count| {
            preambles
                .saturating_add(count_at)
                .saturating_add(usize::from(*count))
                .saturating_add(1 + 1)
        }))
    }

    /// The frame at the start of `bytes`, and how many bytes it took.
    ///
    /// # Errors
    /// Fewer than two preambles, a delimiter HART does not use, a frame cut
    /// off before its checksum, or a checksum that does not check.
    pub fn read(bytes: &[u8]) -> Result<(Self, usize)> {
        let preambles = bytes.iter().take_while(|b| **b == PREAMBLE).count();
        if preambles < MIN_PREAMBLES {
            return Err(protocol_error("fewer than two preambles"));
        }
        let cut = || protocol_error("a frame cut off before its checksum");
        let body = bytes.get(preambles..).ok_or_else(cut)?;
        let (delimiter, after) = body.split_first().ok_or_else(cut)?;
        let kind = Kind::from_bits(*delimiter)?;
        let (address, after) = Address::decode(after, delimiter & LONG_FRAME != 0)?;
        let ([command, count], after) = after.split_first_chunk::<2>().ok_or_else(cut)?;
        let (data, after) = after
            .split_at_checked(usize::from(*count))
            .ok_or_else(cut)?;
        let (_, after) = after.split_first().ok_or_else(cut)?;
        // What is left is the tail of `bytes`, and the frame all before it.
        // The checksum is the parity of the delimiter to the data, so the
        // parity of them and it is zero.
        let taken = bytes.len().saturating_sub(after.len());
        let frame = body
            .get(..body.len().saturating_sub(after.len()))
            .ok_or_else(cut)?;
        if checksum(frame) != 0 {
            return Err(protocol_error("a checksum that does not check"));
        }
        Ok((
            Self {
                kind,
                address,
                command: *command,
                data: data.to_vec(),
            },
            taken,
        ))
    }

    /// Exactly one frame, nothing after it.
    ///
    /// # Errors
    /// As [`Self::read`], or bytes after the checksum.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let (frame, taken) = Self::read(bytes)?;
        if taken != bytes.len() {
            return Err(protocol_error("bytes after the checksum"));
        }
        Ok(frame)
    }
}

/// Whether one frame carries `data`.
fn carried(data: &[u8]) -> Result<()> {
    if data.len() > MAX_DATA {
        return Err(protocol_error("more data than one HART frame carries"));
    }
    Ok(())
}

/// The frame of these parts as the line carries it, preambles first.
fn written(kind: Kind, address: &Address, command: u8, data: &[u8]) -> Result<Vec<u8>> {
    let count = u8::try_from(data.len()).map_err(|error| {
        protocol_error(format!("more data than one HART frame carries: {error}"))
    })?;
    let long = if address.is_long() { LONG_FRAME } else { 0 };
    // The preambles, then what the checksum covers: the delimiter, at most
    // five bytes of address, the command, the count and the data; then the
    // checksum.
    let mut out = Vec::with_capacity(data.len().saturating_add(PREAMBLES + 9));
    out.resize(PREAMBLES, PREAMBLE);
    out.push(kind.bits() | long);
    address.encode(kind, &mut out);
    out.push(command);
    out.push(count);
    out.extend_from_slice(data);
    let check = checksum(out.get(PREAMBLES..).unwrap_or_default());
    out.push(check);
    Ok(out)
}

/// The XOR of every byte from the delimiter to the last data byte.
#[must_use]
pub fn checksum(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0, |acc, byte| acc ^ byte)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    #[test]
    fn short_and_long_frames_round_trip_with_their_checksum() {
        let short = Frame::new(Kind::Stx, Address::Short(0), 0, &[]).expect("frame");
        let bytes = short.encode().expect("encode");
        assert_eq!(
            bytes,
            [0xff, 0xff, 0xff, 0xff, 0xff, 0x02, 0x80, 0x00, 0x00, 0x82]
        );
        assert_eq!(Frame::decode(&bytes).expect("decode"), short);
        let long = Frame::new(
            Kind::Ack,
            Address::Long {
                manufacturer: 0x26,
                device_type: 0xe5,
                device_id: 0x0a_1b2c,
            },
            1,
            &[0, 0, 0x20, 0x41, 0x20, 0, 0],
        )
        .expect("frame");
        let bytes = long.encode().expect("encode");
        assert_eq!(bytes[5], 0x86, "long frame ACK");
        assert_eq!(&bytes[6..11], &[0xa6, 0xe5, 0x0a, 0x1b, 0x2c]);
        assert_eq!(Frame::decode(&bytes).expect("decode"), long);
        let burst = Frame::new(Kind::Back, Address::Short(3), 1, &[0; 7]).expect("frame");
        let mut two = burst.encode().expect("encode");
        assert_eq!(two[6], 0xc3, "burst bit set");
        two.extend(bytes);
        let (first, taken) = Frame::read(&two).expect("first");
        assert_eq!(first, burst);
        assert_eq!(Frame::read(&two[taken..]).expect("second").0, long);
    }

    #[test]
    fn what_is_not_a_frame_is_refused() {
        let frame = Frame::new(Kind::Stx, Address::Short(1), 1, &[]).expect("frame");
        let bytes = frame.encode().expect("encode");
        assert_matches!(Frame::decode(&bytes[4..]), Err(_), "one preamble");
        let mut bad = bytes.clone();
        bad[5] = 0x03;
        assert_matches!(Frame::decode(&bad), Err(_), "delimiter");
        let mut bad = bytes.clone();
        bad[9] ^= 1;
        assert_matches!(Frame::decode(&bad), Err(_), "checksum");
        assert_matches!(Frame::decode(&bytes[..8]), Err(_), "cut off");
        let mut trailing = bytes;
        trailing.push(0);
        assert_matches!(Frame::decode(&trailing), Err(_), "bytes after");
        assert_matches!(
            Frame::new(Kind::Stx, Address::Short(1), 1, &[0; 256]),
            Err(_)
        );
        let over = Frame {
            data: vec![0; MAX_DATA + 1],
            ..frame
        };
        assert_matches!(over.encode(), Err(_), "a count its byte cannot say");
    }

    #[test]
    fn an_address_reads_from_text_and_writes_back_to_it() {
        assert_eq!(Address::parse("7").expect("short"), Address::Short(7));
        assert_eq!(Address::Short(7).to_string(), "7");
        let long = Address::parse("26-e5-0a1b2c").expect("long");
        assert_eq!(
            long,
            Address::Long {
                manufacturer: 0x26,
                device_type: 0xe5,
                device_id: 0x0a_1b2c
            }
        );
        assert_eq!(long.to_string(), "26-e5-0a1b2c");
        assert_matches!(Address::parse("64"), Err(_));
        assert_matches!(Address::parse("zz"), Err(_));
        assert_matches!(Address::parse("26-e5"), Err(_));
        assert_matches!(Address::parse("26-e5-0a-1b"), Err(_));
    }
}
