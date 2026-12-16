// Copyright (c) 2026 ceil.dev
// SPDX-License-Identifier: MIT

//! Frames on a pipe.
//!
//! Each frame is prefixed with its length as a 2-byte big-endian integer, so
//! the maximum frame size is 65,535 bytes. Every portals pipe carries its
//! frames this way, including the stream ether of the C library.

use std::io::{self, ErrorKind, Read, Write};

/// Writes one frame to `to`, prefixed with its length, and flushes `to`, so
/// that the frame is sent immediately.
///
/// # Errors
///
/// Returns an error of kind [`ErrorKind::InvalidInput`] for a frame of more
/// than 65,535 bytes, and writes nothing of it. Returns the writer's own error
/// if writing or flushing fails.
pub fn write_frame<W: Write + ?Sized>(to: &mut W, frame: &[u8]) -> io::Result<()> {
    let Ok(length) = u16::try_from(frame.len()) else {
        let refused = "a frame must be at most 65,535 bytes";
        return Err(io::Error::new(ErrorKind::InvalidInput, refused));
    };
    to.write_all(&[&length.to_be_bytes()[..], frame].concat())?;
    to.flush()
}

/// Reads the next whole frame from `from`, which may be empty.
///
/// Returns `None` if the stream ended between two frames.
///
/// # Errors
///
/// Returns an error of kind [`ErrorKind::UnexpectedEof`] if the stream ended
/// in the middle of a frame, and the stream's own error if reading failed.
pub fn read_frame<R: Read + ?Sized>(from: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut length = [0; 2];
    loop {
        match from.read(&mut length[..1]) {
            Ok(0) => return Ok(None),
            Ok(_) => break,
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    from.read_exact(&mut length[1..])?;
    let mut frame = vec![0; usize::from(u16::from_be_bytes(length))];
    from.read_exact(&mut frame)?;
    Ok(Some(frame))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_go_behind_their_lengths_and_come_back_whole() {
        let mut pipe = Vec::new();
        for frame in [&[1, 2, 3][..], &[], &[7; 0x0102], &[9; 0xffff]] {
            write_frame(&mut pipe, frame).unwrap();
        }
        assert_eq!(pipe[..9], [0, 3, 1, 2, 3, 0, 0, 1, 2]);
        let mut from = pipe.as_slice();
        assert_eq!(read_frame(&mut from).unwrap(), Some(vec![1, 2, 3]));
        assert_eq!(read_frame(&mut from).unwrap(), Some(vec![]));
        assert_eq!(read_frame(&mut from).unwrap(), Some(vec![7; 0x0102]));
        assert_eq!(read_frame(&mut from).unwrap(), Some(vec![9; 0xffff]));
        assert_eq!(read_frame(&mut from).unwrap(), None);
    }

    #[test]
    fn a_stream_that_ends_in_the_middle_of_a_frame_is_refused() {
        for cut in [&[0][..], &[0, 4, 1, 2]] {
            let mut from = cut;
            let refused = read_frame(&mut from).unwrap_err();
            assert_eq!(refused.kind(), ErrorKind::UnexpectedEof, "{cut:?}");
        }
    }

    #[test]
    fn a_frame_too_long_for_two_bytes_is_refused_and_nothing_is_written() {
        let mut pipe = Vec::new();
        let refused = write_frame(&mut pipe, &[0; 0x1_0000]).unwrap_err();
        assert_eq!(refused.kind(), ErrorKind::InvalidInput);
        assert!(pipe.is_empty());
    }
}
