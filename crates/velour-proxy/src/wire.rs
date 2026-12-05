use rustix::fd::{AsFd, BorrowedFd, OwnedFd};
use rustix::net::{
    recvmsg, send, sendmsg, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags,
    SendAncillaryBuffer, SendAncillaryMessage, SendFlags,
};
use std::io::{self, IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::unix::net::UnixStream as StdUnixStream;
use tokio::io::unix::AsyncFd;

/// Sets `O_NONBLOCK` on a Unix stream and wraps it in `tokio::io::unix::AsyncFd`.
pub fn into_async_fd(stream: StdUnixStream) -> io::Result<AsyncFd<OwnedFd>> {
    stream.set_nonblocking(true)?;
    let fd: OwnedFd = stream.into();
    // SAFETY: AsyncFd takes exclusive ownership of the valid, non-blocking OwnedFd.
    Ok(unsafe { AsyncFd::register(fd) }?)
}

/// Receives bytes into `buf` using a pre-allocated initialized `scratch` slice (100% safe, cancel-safe)
/// and appends any `SCM_RIGHTS` fds into `fds_out`.
pub async fn recv_into_with_fds(
    sock: &AsyncFd<OwnedFd>,
    scratch: &mut [u8],
    buf: &mut Vec<u8>,
    fds_out: &mut Vec<OwnedFd>,
) -> io::Result<usize> {
    let mut cmsg_space = [MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(64))];

    loop {
        let mut guard = sock.readable().await?;
        let mut iov = [IoSliceMut::new(scratch)];
        let mut ancillary = RecvAncillaryBuffer::new(&mut cmsg_space);

        match guard.try_io(|inner| {
            recvmsg(
                inner.get_ref(),
                &mut iov,
                &mut ancillary,
                RecvFlags::CMSG_CLOEXEC,
            )
            .map_err(io::Error::from)
        }) {
            Ok(Ok(msg)) => {
                if msg.flags.contains(ReturnFlags::CTRUNC) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "SCM_RIGHTS ancillary buffer truncated (MSG_CTRUNC)",
                    ));
                }
                for cmsg in ancillary.drain() {
                    if let RecvAncillaryMessage::ScmRights(rights) = cmsg {
                        fds_out.extend(rights);
                    }
                }
                if msg.bytes > 0 {
                    buf.extend_from_slice(&scratch[..msg.bytes]);
                }
                return Ok(msg.bytes);
            }
            Ok(Err(e)) => return Err(e),
            Err(_would_block) => continue,
        }
    }
}

/// Sends all bytes and attaches `fds` (via `SCM_RIGHTS`) on the first write.
/// Fast-path calls `send()` directly without awaiting `AsyncFd::writable` when `fds` is empty.
pub async fn send_all_with_fds(
    sock: &AsyncFd<OwnedFd>,
    mut data: &[u8],
    fds: &[OwnedFd],
) -> io::Result<()> {
    let mut pending_fds = fds;

    if pending_fds.is_empty() && !data.is_empty() {
        match send(sock.get_ref(), data, SendFlags::NOSIGNAL) {
            Ok(n) if n == data.len() => return Ok(()),
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "socket write returned 0 bytes",
                ));
            }
            Ok(n) => data = &data[n..],
            Err(err) if err == rustix::io::Errno::AGAIN || err == rustix::io::Errno::WOULDBLOCK => {}
            Err(err) => return Err(io::Error::from(err)),
        }
    }

    while !data.is_empty() {
        let mut guard = sock.writable().await?;

        let res = guard.try_io(|inner| {
            if pending_fds.is_empty() {
                send(inner.get_ref(), data, SendFlags::NOSIGNAL).map_err(io::Error::from)
            } else if pending_fds.len() <= 16 {
                let iov = [IoSlice::new(data)];
                let mut borrowed_arr = [pending_fds[0].as_fd(); 16];
                for (dst, src) in borrowed_arr.iter_mut().zip(pending_fds.iter()) {
                    *dst = src.as_fd();
                }
                let borrowed = &borrowed_arr[..pending_fds.len()];
                let mut space =
                    [MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(16))];
                let mut ancillary = SendAncillaryBuffer::new(&mut space);
                ancillary.push(SendAncillaryMessage::ScmRights(borrowed));
                sendmsg(inner.get_ref(), &iov, &mut ancillary, SendFlags::NOSIGNAL)
                    .map_err(io::Error::from)
            } else {
                let iov = [IoSlice::new(data)];
                let borrowed: Vec<BorrowedFd<'_>> =
                    pending_fds.iter().map(|f| f.as_fd()).collect();
                let mut space = vec![
                    MaybeUninit::<u8>::uninit();
                    rustix::cmsg_space!(ScmRights(borrowed.len()))
                ];
                let mut ancillary = SendAncillaryBuffer::new(&mut space);
                ancillary.push(SendAncillaryMessage::ScmRights(&borrowed));
                sendmsg(inner.get_ref(), &iov, &mut ancillary, SendFlags::NOSIGNAL)
                    .map_err(io::Error::from)
            }
        });

        match res {
            Ok(Ok(0)) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "socket write returned 0 bytes",
                ));
            }
            Ok(Ok(n)) => {
                data = &data[n..];
                pending_fds = &[];
            }
            Ok(Err(e)) => return Err(e),
            Err(_would_block) => continue,
        }
    }

    Ok(())
}

/// Decodes a Wayland fixed-point `24.8` signed value into `f64`.
#[inline]
pub fn wl_fixed_to_f64(fixed: i32) -> f64 {
    fixed as f64 / 256.0
}

/// Encodes an `f64` into a Wayland fixed-point `24.8` signed value.
#[inline]
pub fn wl_fixed_from_f64(val: f64) -> i32 {
    (val * 256.0).round() as i32
}

/// Lifetime-free span of a single Wayland wire message inside a byte buffer.
#[derive(Debug, Clone, Copy)]
pub struct WireMsgSpan {
    pub object_id: u32,
    pub opcode: u16,
    pub offset: usize,
    pub size: usize,
}

impl WireMsgSpan {
    #[inline]
    pub fn payload<'a>(&self, buf: &'a [u8]) -> &'a [u8] {
        &buf[self.offset + 8..self.offset + self.size]
    }

    #[inline]
    pub fn raw<'a>(&self, buf: &'a [u8]) -> &'a [u8] {
        &buf[self.offset..self.offset + self.size]
    }
}

/// Parses complete Wayland wire message spans into a reusable `Vec<WireMsgSpan>`.
pub fn parse_message_spans(buf: &[u8], out: &mut Vec<WireMsgSpan>) -> io::Result<usize> {
    out.clear();
    let mut offset = 0usize;

    while buf.len() - offset >= 8 {
        let object_id = u32::from_ne_bytes(buf[offset..offset + 4].try_into().unwrap());
        let size_opcode = u32::from_ne_bytes(buf[offset + 4..offset + 8].try_into().unwrap());
        let size = (size_opcode >> 16) as usize;
        let opcode = (size_opcode & 0xFFFF) as u16;

        if size < 8 || size % 4 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid Wayland message size: {size}"),
            ));
        }

        if buf.len() - offset < size {
            break;
        }

        out.push(WireMsgSpan {
            object_id,
            opcode,
            offset,
            size,
        });
        offset += size;
    }

    Ok(offset)
}

#[cfg(test)]
#[derive(Debug, Clone, Copy)]
pub struct WireMsg<'a> {
    pub object_id: u32,
    pub opcode: u16,
    pub payload: &'a [u8],
    #[allow(dead_code)]
    pub raw: &'a [u8],
}

#[cfg(test)]
pub fn parse_messages(buf: &[u8]) -> io::Result<(Vec<WireMsg<'_>>, usize)> {
    let mut spans = Vec::new();
    let consumed = parse_message_spans(buf, &mut spans)?;
    let out = spans
        .into_iter()
        .map(|s| WireMsg {
            object_id: s.object_id,
            opcode: s.opcode,
            payload: s.payload(buf),
            raw: s.raw(buf),
        })
        .collect();
    Ok((out, consumed))
}

/// Reads a `u32` at `offset` from a Wayland message payload.
#[inline]
pub fn read_u32(payload: &[u8], offset: usize) -> Option<u32> {
    let slice = payload.get(offset..offset + 4)?;
    Some(u32::from_ne_bytes(slice.try_into().unwrap()))
}

/// Reads an `i32` at `offset` from a Wayland message payload.
#[inline]
pub fn read_i32(payload: &[u8], offset: usize) -> Option<i32> {
    let slice = payload.get(offset..offset + 4)?;
    Some(i32::from_ne_bytes(slice.try_into().unwrap()))
}

/// Reads a Wayland length-prefixed NUL-terminated string at `offset`, returning `(string, next_aligned_offset)`.
pub fn read_string(payload: &[u8], offset: usize) -> Option<(String, usize)> {
    let len = read_u32(payload, offset)? as usize;
    if len == 0 {
        return Some((String::new(), offset + 4));
    }
    let start = offset + 4;
    let end = start.checked_add(len)?;
    let bytes = payload.get(start..end)?;
    let trimmed = bytes.strip_suffix(&[0]).unwrap_or(bytes);
    let s = String::from_utf8_lossy(trimmed).into_owned();
    let padded_len = (len + 3) & !3;
    Some((s, start + padded_len))
}

/// Encodes a Wayland wire message into `out`.
#[inline]
pub fn encode_msg(object_id: u32, opcode: u16, payload_words: &[u32], out: &mut Vec<u8>) {
    let size = 8 + payload_words.len() * 4;
    let size_opcode = ((size as u32) << 16) | (opcode as u32);
    out.extend_from_slice(&object_id.to_ne_bytes());
    out.extend_from_slice(&size_opcode.to_ne_bytes());
    for word in payload_words {
        out.extend_from_slice(&word.to_ne_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_and_parse_roundtrip() {
        let mut buf = Vec::new();
        encode_msg(7, 4, &[1234, 0, wl_fixed_from_f64(15.0) as u32], &mut buf);
        encode_msg(7, 5, &[], &mut buf);

        let (msgs, consumed) = parse_messages(&buf).unwrap();
        assert_eq!(consumed, buf.len());
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].object_id, 7);
        assert_eq!(msgs[0].opcode, 4);
        assert_eq!(read_u32(msgs[0].payload, 0), Some(1234));
        assert_eq!(wl_fixed_to_f64(read_i32(msgs[0].payload, 8).unwrap()), 15.0);
        assert_eq!(msgs[1].opcode, 5);
        assert!(msgs[1].payload.is_empty());
    }

    #[test]
    fn wl_fixed_conversion() {
        let v = -12.5;
        let fixed = wl_fixed_from_f64(v);
        assert!((wl_fixed_to_f64(fixed) - v).abs() < 0.01);
    }
}
