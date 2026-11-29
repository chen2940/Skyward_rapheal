//! The older layout, which the phone's hardware services still speak. A
//! call in it carries plain numbers the way the newer one does, but hands
//! anything longer over as an address: the driver copies what the address
//! points at into the far side's own room and rewrites the address to
//! match. Where the newer layout writes a length and then the bytes, this
//! one writes a frame saying where the bytes are, and then an address for
//! the bytes themselves pointing back at that frame.

use crate::parcel::Payload;
use anyhow::{bail, Context, Result};

/// An address a call hands over, as the driver carries it.
const ADDRESS: u32 = u32::from_be_bytes([b'p', b't', b'*', 0x85]);

/// An object in the sending process, as the driver carries it.
const OBJECT: u32 = u32::from_be_bytes([b's', b'h', b'*', 0x85]);

/// The bytes this address points at sit inside what another address of the
/// same call points at.
const INSIDE_ANOTHER: u32 = 1;

/// How much room an address takes among the values.
const ADDRESS_BYTES: usize = 40;

/// How much room an object takes among the values. The newer layout adds a
/// word saying how far the object's interface travels; this one does not.
const OBJECT_BYTES: usize = 24;

/// A frame as the phone's own libraries hold one in memory: where the bytes
/// are, how many there are, and whether whoever holds it frees them.
const FRAME_BYTES: usize = 16;

#[cfg(target_os = "android")]
const DIRECTORY: &str = "android.hidl.manager@1.0::IServiceManager";

/// What the driver copies for an address is rounded up to a whole word.
const WORD: u64 = 8;

/// A call being written. What the addresses point at is kept here too, so
/// it stays where it is until the driver has read it.
#[derive(Default)]
pub struct Message {
    data: Vec<u8>,
    addresses: Vec<u64>,
    held: Vec<Box<[u8]>>,
    pointed: u64,
}

impl Message {
    /// A call to `interface`, opened with the name the far side checks
    /// before it looks at anything the method itself takes.
    pub fn call(interface: &str) -> Message {
        let mut m = Message::default();
        m.data.extend_from_slice(interface.as_bytes());
        m.data.push(0);
        while !m.data.len().is_multiple_of(4) {
            m.data.push(0);
        }
        m
    }

    pub fn u32(&mut self, v: u32) {
        self.data.extend_from_slice(&v.to_le_bytes());
    }

    pub fn u64(&mut self, v: u64) {
        self.data.extend_from_slice(&v.to_le_bytes());
    }

    /// A run of bytes: the frame that says where they are, then an address
    /// for the bytes themselves.
    pub fn bytes(&mut self, value: &[u8]) {
        let at = if value.is_empty() { 0 } else { self.keep(value.to_vec()) };
        self.framed(at, value.len(), value.len());
    }

    /// A fixed-size HIDL struct with any vector frame already in place.
    /// Each entry names the byte offset of a vector's pointer and its backing bytes.
    pub fn structure(&mut self, raw: Vec<u8>, fields: &[(usize, &[u8])]) {
        let length = raw.len();
        let (at, fields) = self.keep_fields(raw, fields);
        let parent = self.address(at, length, None);
        self.embedded(parent, &fields);
    }

    /// A vector of fixed-size HIDL structs with embedded vector fields.
    pub fn structures(&mut self, raw: Vec<u8>, count: usize, fields: &[(usize, &[u8])]) {
        let length = raw.len();
        let (at, fields) = self.keep_fields(raw, fields);
        let array = self.framed(at, count, length);
        self.embedded(array, &fields);
    }

    fn keep_fields(&mut self, mut raw: Vec<u8>, fields: &[(usize, &[u8])]) -> (u64, Vec<(usize, u64, usize)>) {
        let fields = fields.iter().map(|&(offset, bytes)| {
            let at = if bytes.is_empty() { 0 } else { self.keep(bytes.to_vec()) };
            raw[offset..offset + 8].copy_from_slice(&at.to_le_bytes());
            (offset, at, bytes.len())
        }).collect();
        (if raw.is_empty() { 0 } else { self.keep(raw) }, fields)
    }

    fn embedded(&mut self, parent: usize, fields: &[(usize, u64, usize)]) {
        for &(offset, at, length) in fields {
            self.address_at(at, length, Some(parent), offset);
        }
    }

    /// Text, which is a run of bytes with a terminator the count leaves
    /// out.
    pub fn text(&mut self, value: &str) {
        let mut raw = value.as_bytes().to_vec();
        raw.push(0);
        let at = self.keep(raw);
        self.framed(at, value.len(), value.len() + 1);
    }

    /// Hold on to bytes the driver will read, and say where they are.
    fn keep(&mut self, bytes: Vec<u8>) -> u64 {
        let bytes = bytes.into_boxed_slice();
        let at = bytes.as_ptr() as u64;
        self.held.push(bytes);
        at
    }

    /// The pair of addresses a run of bytes is written as: the frame, and
    /// then the bytes it points at.
    fn framed(&mut self, at: u64, count: usize, length: usize) -> usize {
        let mut frame = Vec::with_capacity(FRAME_BYTES);
        frame.extend_from_slice(&at.to_le_bytes());
        frame.extend_from_slice(&(count as u32).to_le_bytes());
        // Whoever reads the frame does not free what it points at.
        frame.extend_from_slice(&[0; 4]);
        let frame_at = self.keep(frame);
        let parent = self.address(frame_at, FRAME_BYTES, None);
        self.address(at, length, Some(parent))
    }

    /// Write an address among the values and say where it sits, which is
    /// how the driver finds it. The answer is which address this is, for
    /// the one pointing inside it to name.
    fn address(&mut self, at: u64, length: usize, inside: Option<usize>) -> usize {
        self.address_at(at, length, inside, 0)
    }

    fn address_at(&mut self, at: u64, length: usize, inside: Option<usize>, offset: usize) -> usize {
        let which = self.addresses.len();
        self.addresses.push(self.data.len() as u64);
        self.data.extend_from_slice(&ADDRESS.to_le_bytes());
        self.data.extend_from_slice(&inside.map_or(0, |_| INSIDE_ANOTHER).to_le_bytes());
        self.data.extend_from_slice(&at.to_le_bytes());
        self.data.extend_from_slice(&(length as u64).to_le_bytes());
        self.data.extend_from_slice(&(inside.unwrap_or(0) as u64).to_le_bytes());
        self.data.extend_from_slice(&(offset as u64).to_le_bytes());
        self.pointed += (length as u64).next_multiple_of(WORD);
        which
    }
}

impl Payload for Message {
    fn values(&self) -> &[u8] {
        &self.data
    }

    fn addresses(&self) -> &[u64] {
        &self.addresses
    }

    fn pointed(&self) -> u64 {
        self.pointed
    }
}

/// Reads back what a hardware service answered.
pub struct Answer<'a> {
    data: &'a [u8],
    offsets: &'a [u64],
    at: usize,
}

impl<'a> Answer<'a> {
    pub fn new(data: &'a [u8]) -> Answer<'a> {
        Answer { data, offsets: &[], at: 0 }
    }

    #[cfg(target_os = "android")]
    pub fn from_reply(reply: &'a crate::driver::Reply<'_>) -> Self {
        Self { data: reply.bytes(), offsets: reply.offsets(), at: 0 }
    }

    /// Whether the call went through. A service that refused says so first,
    /// and says why in the text that follows.
    pub fn status(&mut self) -> Result<()> {
        let code = self.i32().context("read whether the service took the call")?;
        if code == 0 {
            return Ok(());
        }
        match self.text() {
            Ok(why) if !why.is_empty() => bail!("the service refused the call: {why}"),
            _ => bail!("the service refused the call with its code {code}"),
        }
    }

    pub fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into().expect("four bytes")))
    }

    pub fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().expect("eight bytes")))
    }

    /// A framed vector of bytes.
    pub fn bytes(&mut self) -> Result<&'a [u8]> {
        let frame = self.pointed()?;
        let count = frame.get(8..12).context("missing HIDL vector length")?;
        let count = u32::from_le_bytes(count.try_into().expect("four bytes")) as usize;
        let raw = self.pointed()?;
        anyhow::ensure!(raw.len() == count, "invalid HIDL vector length");
        Ok(raw)
    }

    /// A truth value: a byte, padded to four as everything is.
    pub fn bool(&mut self) -> Result<bool> {
        Ok(self.take(4)?[0] != 0)
    }

    /// The bytes an address in the reply points at. The driver has already
    /// moved them into this program's own room and rewritten the address,
    /// so they are read where they lie.
    pub fn pointed(&mut self) -> Result<&'a [u8]> {
        let offset = self.at;
        let relocated = self.offsets.binary_search(&(offset as u64)).is_ok();
        let raw = self.take(ADDRESS_BYTES)?;
        let kind = u32::from_le_bytes(raw[0..4].try_into().expect("four bytes"));
        if kind != ADDRESS {
            bail!("the reply holds {kind:#x} where an address was expected");
        }
        let at = u64::from_le_bytes(raw[8..16].try_into().expect("eight bytes"));
        let length = u64::from_le_bytes(raw[16..24].try_into().expect("eight bytes"));
        // libhwbinder emits a null embedded buffer inline for an empty vector,
        // and only adds non-null buffers to the Binder object table.
        anyhow::ensure!(relocated || (at == 0 && length == 0), "reply has no Binder buffer at byte {offset}");
        if length == 0 {
            return Ok(&[]);
        }
        if at == 0 {
            bail!("the service left out something the call asked for");
        }
        Ok(unsafe { std::slice::from_raw_parts(at as *const u8, length as usize) })
    }

    /// Text the far side wrote as its own value rather than as a frame.
    fn text(&mut self) -> Result<String> {
        let units = self.i32()?;
        if units < 0 {
            bail!("text of length {units} was read where some was expected");
        }
        let raw = self.take((units as usize + 1) * 2)?;
        while !self.at.is_multiple_of(4) && self.at < self.data.len() {
            self.at += 1;
        }
        let utf16: Vec<u16> = raw[..units as usize * 2].as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        Ok(String::from_utf16_lossy(&utf16))
    }

    /// The handle of an object in the answering process.
    pub fn object(&mut self) -> Result<Option<u32>> {
        let raw = self.take(OBJECT_BYTES)?;
        let kind = u32::from_le_bytes(raw[0..4].try_into().expect("four bytes"));
        let handle = u32::from_le_bytes(raw[8..12].try_into().expect("four bytes"));
        Ok((kind == OBJECT).then_some(handle))
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.at + n;
        if end > self.data.len() {
            bail!("the reply holds {} bytes, {n} more were read at {}", self.data.len(), self.at);
        }
        let out = &self.data[self.at..end];
        self.at = end;
        Ok(out)
    }
}

/// The hardware service serving `interface` as `instance`, or `None` while
/// nothing has registered it.
#[cfg(target_os = "android")]
pub fn find<'a>(binder: &'a crate::driver::Binder, interface: &str, instance: &str) -> Result<Option<crate::driver::Handle<'a>>> {
    use crate::driver::Handle;
    // The directory the phone's hardware services register with, which is
    // a second one beside the directory the rest of the phone uses, and
    // the call that asks it for a service.
    const GET: u32 = 1;
    let directory = binder.directory()?;
    let mut call = Message::call(DIRECTORY);
    call.text(interface);
    call.text(instance);
    let reply = directory.transact(GET, &call).with_context(|| format!("look up {interface}/{instance}"))?;
    let mut read = Answer::from_reply(&reply);
    read.status().with_context(|| format!("look up {interface}/{instance}"))?;
    match read.object().with_context(|| format!("read what the directory answered for {interface}"))? {
        Some(handle) => Ok(Some(Handle::hold(reply.binder(), handle)?)),
        None => Ok(None),
    }
}

/// List registered services without requesting that init start a missing one.
#[cfg(target_os = "android")]
pub fn names(binder: &crate::driver::Binder) -> Result<Vec<String>> {
    const LIST: u32 = 4;
    let reply = binder.directory()?.transact(LIST, &Message::call(DIRECTORY)).context("list registered HIDL services")?;
    read_names(&mut Answer::from_reply(&reply))
}

#[cfg(any(target_os = "android", test))]
fn read_names(read: &mut Answer) -> Result<Vec<String>> {
    use anyhow::ensure;
    fn count(frame: &[u8]) -> Result<usize> {
        ensure!(frame.len() == FRAME_BYTES, "invalid HIDL frame size: {}", frame.len());
        Ok(u32::from_le_bytes(frame[8..12].try_into().expect("four bytes")) as usize)
    }

    read.status()?;
    let length = count(read.pointed()?)?;
    if length == 0 {
        return Ok(Vec::new());
    }
    let (frames, remainder) = read.pointed()?.as_chunks::<FRAME_BYTES>();
    ensure!(frames.len() == length && remainder.is_empty(), "invalid HIDL service list length");
    frames.iter().map(|frame| {
        let length = count(frame)?;
        let raw = read.pointed()?;
        ensure!(raw.last() == Some(&0) && raw.len() - 1 == length, "invalid HIDL service name length");
        Ok(std::str::from_utf8(&raw[..length])?.to_owned())
    }).collect()
}

/// The name a hardware service gives for the interface it was reached by,
/// which is what a call that changes nothing answers.
#[cfg(target_os = "android")]
pub fn describes(service: &crate::driver::Handle) -> Result<String> {
    // Every hardware service serves this interface besides its own, and a
    // call on it is named as being on it whatever else the service serves.
    const BASE: &str = "android.hidl.base@1.0::IBase";
    const DESCRIBE: u32 = 256_136_003;
    let reply = service.transact(DESCRIBE, &Message::call(BASE)).context("ask the service what it serves")?;
    let mut read = Answer::from_reply(&reply);
    read.status().context("ask the service what it serves")?;
    let frame = read.pointed().context("read the frame of what the service serves")?;
    if frame.len() < FRAME_BYTES {
        bail!("the service answered a frame of {} bytes", frame.len());
    }
    let name = read.pointed().context("read the name of what the service serves")?;
    Ok(String::from_utf8_lossy(name.trim_suffix(&[0])).into_owned())
}

pub fn security_level(reply: &[u8]) -> Result<i32> {
    let mut read = Answer::new(reply);
    read.status()?;
    read.i32().context("read the Keymaster security level")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_struct_vector_relocates_only_its_embedded_pointer_fields() {
        let mut message = Message::default();
        let mut raw = vec![0; 48];
        raw[8..12].copy_from_slice(&3u32.to_le_bytes());
        message.structures(raw, 2, &[(0, b"abc"), (32, &[])]);

        let header = &message.held[2];
        let entries = &message.held[1];
        let blob = &message.held[0];
        assert_eq!(&header[..8], &(entries.as_ptr() as u64).to_le_bytes());
        assert_eq!(&header[8..12], &2u32.to_le_bytes());
        assert_eq!(&entries[..8], &(blob.as_ptr() as u64).to_le_bytes());
        assert_eq!(&entries[32..40], &[0; 8]);

        let (objects, remainder) = message.data.as_chunks::<ADDRESS_BYTES>();
        assert!(remainder.is_empty());
        let relocations: Vec<_> = objects.iter().map(|obj| {
            let read = |offset| u64::from_le_bytes(obj[offset..offset + 8].try_into().unwrap());
            (read(24), read(32))
        }).collect();
        assert_eq!(relocations, [(0, 0), (0, 0), (1, 0), (1, 32)]);
    }

    #[test]
    fn a_null_empty_buffer_needs_no_binder_object_table_entry() {
        let mut raw = [0; ADDRESS_BYTES];
        raw[..4].copy_from_slice(&ADDRESS.to_le_bytes());
        assert!(Answer::new(&raw).pointed().unwrap().is_empty());
        raw[8] = 1;
        raw[16] = 1;
        assert!(Answer::new(&raw).pointed().is_err());
    }

    #[test]
    fn hardware_info_checks_transport_before_level() {
        assert_eq!(security_level(&[0, 0, 0, 0, 1, 0, 0, 0]).unwrap(), 1);
        assert!(security_level(&[1, 0, 0, 0, 1, 0, 0, 0]).is_err());
        assert!(security_level(&[0, 0, 0, 0, 1]).is_err());
    }

    #[test]
    fn a_service_list_contains_a_vector_of_string_frames() {
        fn frame(size: u32) -> [u8; FRAME_BYTES] {
            let mut raw = [0; FRAME_BYTES];
            raw[8..12].copy_from_slice(&size.to_le_bytes());
            raw
        }

        let entries = [frame(3), frame(6)].concat();
        let header = frame(2);
        let mut message = Message::default();
        message.u32(0);
        message.address(header.as_ptr() as u64, header.len(), None);
        message.address(entries.as_ptr() as u64, entries.len(), Some(0));
        let first = c"a/b";
        message.address(first.as_ptr() as u64, first.to_bytes_with_nul().len(), Some(1));
        assert!(read_names(&mut Answer { data: &message.data, offsets: &message.addresses, at: 0 }).is_err(), "truncated response");
        let second = c"cd/efg";
        message.address(second.as_ptr() as u64, second.to_bytes_with_nul().len(), Some(1));
        assert_eq!(read_names(&mut Answer { data: &message.data, offsets: &message.addresses, at: 0 }).unwrap(), ["a/b", "cd/efg"]);
    }

    /// Reads the parts of a written call back out of its own memory, the
    /// way the driver does: the values, and each address among them.
    fn written(m: &Message) -> Vec<(u32, u64, Vec<u8>)> {
        m.addresses
            .iter()
            .map(|at| {
                let raw = &m.data[*at as usize..*at as usize + ADDRESS_BYTES];
                let flags = u32::from_le_bytes(raw[4..8].try_into().unwrap());
                let points = u64::from_le_bytes(raw[8..16].try_into().unwrap());
                let length = u64::from_le_bytes(raw[16..24].try_into().unwrap()) as usize;
                let inside = u64::from_le_bytes(raw[24..32].try_into().unwrap());
                let bytes = unsafe { std::slice::from_raw_parts(points as *const u8, length) }.to_vec();
                assert_eq!(u32::from_le_bytes(raw[0..4].try_into().unwrap()), ADDRESS);
                assert_eq!(u64::from_le_bytes(raw[32..40].try_into().unwrap()), 0);
                (flags, inside, bytes)
            })
            .collect()
    }

    #[test]
    fn a_call_opens_with_the_interface_name_and_a_terminator() {
        let m = Message::call("a.b@1.0::IC");
        assert_eq!(&m.data[..11], b"a.b@1.0::IC");
        assert_eq!(m.data.len(), 12, "the name, its terminator, and padding to four");
        assert_eq!(m.data[11], 0);
        assert!(m.addresses.is_empty());
    }

    #[test]
    fn numbers_are_written_where_they_fall() {
        let mut m = Message::call("a.b@1.0::IC");
        m.u32(7);
        m.u64(1 << 40);
        assert_eq!(m.data.len(), 12 + 4 + 8, "a word is not moved to a boundary of its own");
        assert_eq!(u32::from_le_bytes(m.data[12..16].try_into().unwrap()), 7);
        assert_eq!(u64::from_le_bytes(m.data[16..24].try_into().unwrap()), 1 << 40);
    }

    #[test]
    fn bytes_are_written_as_a_frame_and_the_bytes_it_points_at() {
        let mut m = Message::call("a.b@1.0::IC");
        m.bytes(&[1, 2, 3]);
        let parts = written(&m);
        assert_eq!(parts.len(), 2, "the frame, then the bytes");
        assert_eq!(parts[0].0, 0, "the frame points inside nothing");
        assert_eq!(parts[0].2.len(), FRAME_BYTES);
        assert_eq!(u32::from_le_bytes(parts[0].2[8..12].try_into().unwrap()), 3, "how many bytes there are");
        assert_eq!(parts[1].0, INSIDE_ANOTHER, "the bytes sit inside the frame");
        assert_eq!(parts[1].1, 0, "inside the first address of the call");
        assert_eq!(parts[1].2, vec![1, 2, 3]);
        assert_eq!(m.pointed, FRAME_BYTES as u64 + WORD, "both rounded up to a word");
    }

    #[test]
    fn text_counts_its_characters_and_carries_a_terminator() {
        let mut m = Message::call("a.b@1.0::IC");
        m.text("default");
        let parts = written(&m);
        assert_eq!(u32::from_le_bytes(parts[0].2[8..12].try_into().unwrap()), 7, "the terminator is not counted");
        assert_eq!(parts[1].2, b"default\0", "but it is carried");
    }

    #[test]
    fn the_frame_points_at_the_bytes_that_follow_it() {
        let mut m = Message::call("a.b@1.0::IC");
        m.bytes(&[9; 5]);
        let parts = written(&m);
        let in_frame = u64::from_le_bytes(parts[0].2[0..8].try_into().unwrap());
        let raw = &m.data[m.addresses[1] as usize..];
        assert_eq!(in_frame, u64::from_le_bytes(raw[8..16].try_into().unwrap()));
    }

    #[test]
    fn a_service_that_refused_the_call_is_an_error() {
        let mut reply = 3i32.to_le_bytes().to_vec();
        reply.extend_from_slice(&(-1i32).to_le_bytes());
        assert!(Answer::new(&reply).status().is_err());
        assert!(Answer::new(&0i32.to_le_bytes()).status().is_ok());
    }

    #[test]
    fn reading_past_the_end_of_a_reply_is_an_error() {
        assert!(Answer::new(&[]).i32().is_err());
        assert!(Answer::new(&[0; 8]).pointed().is_err());
    }

    #[test]
    fn a_truth_value_is_a_byte_padded_to_four() {
        let mut read = Answer::new(&[1, 0, 0, 0, 0, 0, 0, 0, 7, 0, 0, 0]);
        assert!(read.bool().unwrap());
        assert!(!read.bool().unwrap());
        assert_eq!(read.i32().unwrap(), 7, "what follows it starts four bytes on");
        assert!(Answer::new(&[1, 0]).bool().is_err());
    }
}
