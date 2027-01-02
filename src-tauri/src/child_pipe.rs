//! Nonblocking reads on a single-owner child process pipe. Callers decide
//! how long to wait and how much data to retain after the parent exits.
use std::io::{self, Read};
#[cfg(unix)]
pub(crate) use std::os::fd::AsFd as PipeHandle;
#[cfg(windows)]
pub(crate) use std::os::windows::io::AsRawHandle as PipeHandle;

pub(crate) fn nonblocking(reader: &impl PipeHandle) -> io::Result<()> {
    #[cfg(unix)]
    {
        use rustix::fs::{fcntl_getfl, fcntl_setfl, OFlags};
        fcntl_setfl(reader, fcntl_getfl(reader)? | OFlags::NONBLOCK)?;
    }

    #[cfg(windows)]
    let _ = reader;
    Ok(())
}

pub(crate) fn read_available(
    reader: &mut (impl Read + PipeHandle),
    buf: &mut [u8],
) -> io::Result<usize> {
    #[cfg(windows)]
    let buf = {
        use windows_sys::Win32::{Foundation::ERROR_BROKEN_PIPE, System::Pipes::PeekNamedPipe};
        let mut available = 0;
        // SAFETY: the pipe is owned by this single reader, and the only
        // output pointer is to a live u32. Never block waiting for bytes.
        if unsafe {
            PeekNamedPipe(
                reader.as_raw_handle(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                &mut available,
                std::ptr::null_mut(),
            )
        } == 0
        {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) {
                return Ok(0);
            }
            return Err(error);
        }
        if available == 0 {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let count = (available as usize).min(buf.len());
        &mut buf[..count]
    };

    reader.read(buf)
}
