//! Receives an open file from another process over a Unix socket.

use crate::Result;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;

/// None if the other side closed without sending a descriptor.
pub fn receive_fd(socket: &UnixStream) -> Result<Option<OwnedFd>> {
    let mut byte = [0u8; 16];
    let mut iov = libc::iovec { iov_base: byte.as_mut_ptr().cast(), iov_len: byte.len() };
    let mut control = [0u64; 8]; // u64 for alignment
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr().cast();
    msg.msg_controllen = std::mem::size_of_val(&control) as _;
    loop {
        let n = unsafe { libc::recvmsg(socket.as_raw_fd(), &mut msg, 0) };
        if n >= 0 {
            break;
        }
        let e = std::io::Error::last_os_error();
        if e.kind() != std::io::ErrorKind::Interrupted {
            return Err(e.into());
        }
    }
    unsafe {
        let hdr = libc::CMSG_FIRSTHDR(&msg);
        if hdr.is_null()
            || (*hdr).cmsg_level != libc::SOL_SOCKET
            || (*hdr).cmsg_type != libc::SCM_RIGHTS
        {
            return Ok(None);
        }
        let fd = std::ptr::read_unaligned(libc::CMSG_DATA(hdr) as *const libc::c_int);
        // Programs we start must not keep the drive in use.
        libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        Ok(Some(OwnedFd::from_raw_fd(fd)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Seek, Write};

    /// Plays the part of Apple's authopen.
    fn send_fd(socket: &UnixStream, fd: libc::c_int) {
        let mut byte = [0u8; 1];
        let mut iov = libc::iovec { iov_base: byte.as_mut_ptr().cast(), iov_len: 1 };
        let mut control = [0u64; 8];
        unsafe {
            let mut msg: libc::msghdr = std::mem::zeroed();
            msg.msg_iov = &mut iov;
            msg.msg_iovlen = 1;
            msg.msg_control = control.as_mut_ptr().cast();
            msg.msg_controllen = libc::CMSG_SPACE(4) as _;
            let hdr = libc::CMSG_FIRSTHDR(&msg);
            (*hdr).cmsg_level = libc::SOL_SOCKET;
            (*hdr).cmsg_type = libc::SCM_RIGHTS;
            (*hdr).cmsg_len = libc::CMSG_LEN(4) as _;
            std::ptr::write_unaligned(libc::CMSG_DATA(hdr) as *mut libc::c_int, fd);
            assert_eq!(libc::sendmsg(socket.as_raw_fd(), &msg, 0), 1);
        }
    }

    #[test]
    fn receives_a_working_file() {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"disco").unwrap();
        file.rewind().unwrap();
        let (ours, theirs) = UnixStream::pair().unwrap();
        send_fd(&theirs, file.as_raw_fd());
        drop(file);
        let mut got = std::fs::File::from(receive_fd(&ours).unwrap().expect("a descriptor"));
        assert_eq!(unsafe { libc::fcntl(got.as_raw_fd(), libc::F_GETFD) }, libc::FD_CLOEXEC);
        let mut text = String::new();
        got.read_to_string(&mut text).unwrap();
        assert_eq!(text, "disco");
    }

    #[test]
    fn refusal_is_not_an_error() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        drop(theirs); // authopen exits without sending anything
        assert!(receive_fd(&ours).unwrap().is_none());
    }
}
