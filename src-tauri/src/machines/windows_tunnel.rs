//! Detached helpers outlive the CLI. Neither a loopback port nor a recycled PID
//! proves that the helper for a saved destination is still running.
use super::TUNNEL_PID_FILE;
use serde::{Deserialize, Serialize};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::{fs, io, path::Path, process::Child};
use windows_sys::Win32::{
    Foundation::{ERROR_INVALID_PARAMETER, FILETIME, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::{
        GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, TerminateProcess,
        WaitForSingleObject, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    },
};

#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct Helper {
    pid: u32,
    port: u16,
    created: u64,
    image: String,
}

fn identify(handle: HANDLE, pid: u32, port: u16) -> io::Result<Helper> {
    let [mut start, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
    let mut image = vec![0u16; 32768];
    let mut len = image.len() as u32;
    // SAFETY: the caller holds the process handle for both queries and all
    // output buffers remain valid for the duration of each synchronous call.
    unsafe {
        if GetProcessTimes(handle, &mut start, &mut exit, &mut kernel, &mut user) == 0
            || QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, image.as_mut_ptr(), &mut len)
                == 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(Helper {
        pid,
        port,
        created: (u64::from(start.dwHighDateTime) << 32) | u64::from(start.dwLowDateTime),
        image: String::from_utf16(&image[..len as usize]).map_err(io::Error::other)?,
    })
}

pub(super) fn encode(child: &Child, port: u16) -> io::Result<Vec<u8>> {
    let helper = identify(child.as_raw_handle(), child.id(), port)?;
    serde_json::to_vec(&helper).map_err(io::Error::other)
}

fn exited(handle: &OwnedHandle, timeout_ms: u32) -> io::Result<bool> {
    // SAFETY: the borrowed handle is open with PROCESS_SYNCHRONIZE.
    match unsafe { WaitForSingleObject(handle.as_raw_handle(), timeout_ms) } {
        WAIT_OBJECT_0 => Ok(true),
        WAIT_TIMEOUT => Ok(false),
        _ => Err(io::Error::last_os_error()),
    }
}

fn verified(runtime: &Path, rights: u32) -> io::Result<Option<(OwnedHandle, u16)>> {
    let bytes = match fs::read(runtime.join(TUNNEL_PID_FILE)) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    // A legacy bare PID or a corrupt record never authorizes a signal or probe.
    let Ok(saved) = serde_json::from_slice::<Helper>(&bytes) else {
        return Ok(None);
    };
    if saved.pid <= 4 || saved.pid == std::process::id() || saved.port == 0 {
        return Ok(None);
    }
    let rights = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE | rights;
    // SAFETY: successful OpenProcess transfers one handle to OwnedHandle.
    let raw = unsafe { OpenProcess(rights, 0, saved.pid) };
    if raw.is_null() {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
            return Ok(None); // the helper already exited
        }
        return Err(error);
    }
    let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
    if exited(&handle, 0)? || identify(handle.as_raw_handle(), saved.pid, saved.port)? != saved {
        return Ok(None);
    }
    Ok(Some((handle, saved.port)))
}

pub(super) fn live_port(runtime: &Path) -> Option<u16> {
    verified(runtime, 0).ok().flatten().map(|(_, port)| port)
}

pub(super) fn stop(runtime: &Path, ssm: bool) -> io::Result<()> {
    let Some((handle, _)) = verified(runtime, PROCESS_TERMINATE)? else {
        return Ok(());
    };
    if ssm {
        let _ = fs::write(runtime.join("tunnel.stop"), b"1");
        if exited(&handle, 750)? {
            return Ok(());
        }
    }
    // SAFETY: terminate the verified object through the same handle, even if
    // the process exits and Windows recycles its number during cleanup.
    if unsafe { TerminateProcess(handle.as_raw_handle(), 1) } == 0 {
        let error = io::Error::last_os_error();
        if !exited(&handle, 0)? {
            return Err(error);
        }
    }
    if !exited(&handle, 2000)? {
        return Err(io::ErrorKind::TimedOut.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "invoked only as a disposable tunnel helper"]
    fn idle_helper() {
        std::thread::sleep(std::time::Duration::from_secs(10));
    }

    #[test]
    fn cleanup_checks_the_live_helper_before_reusing_or_stopping_it() {
        let runtime = tempfile::tempdir().unwrap();
        let record = runtime.path().join(TUNNEL_PID_FILE);
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "machines::windows_tunnel::tests::idle_helper",
            ])
            .spawn()
            .unwrap();
        let data = encode(&child, 12345).unwrap();
        let mut stale: Helper = serde_json::from_slice(&data).unwrap();
        stale.created ^= 1;
        for bytes in [
            child.id().to_string().into_bytes(),
            serde_json::to_vec(&stale).unwrap(),
        ] {
            fs::write(&record, bytes).unwrap();
            assert_eq!(live_port(runtime.path()), None);
            stop(runtime.path(), false).unwrap();
            assert!(child.try_wait().unwrap().is_none());
        }
        fs::write(&record, data).unwrap();
        assert_eq!(live_port(runtime.path()), Some(12345));
        stop(runtime.path(), false).unwrap();
        assert!(child.try_wait().unwrap().is_some());
        assert_eq!(live_port(runtime.path()), None);
    }
}
