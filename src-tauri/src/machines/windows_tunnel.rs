//! Detached helpers outlive the CLI. Neither a loopback port nor a recycled PID
//! proves that the helper for a saved destination is still running.
use super::TUNNEL_PID_FILE;
use serde::{Deserialize, Serialize};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::{fs, io, path::Path, process::Child};
use windows_sys::Win32::{
    Foundation::{
        ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_PARAMETER, FILETIME, HANDLE, WAIT_OBJECT_0,
        WAIT_TIMEOUT,
    },
    NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, MIB_TCP_STATE_ESTAB,
        TCP_TABLE_OWNER_PID_CONNECTIONS,
    },
    Networking::WinSock::AF_INET,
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

fn verified(runtime: &Path, rights: u32) -> io::Result<Option<(OwnedHandle, Helper)>> {
    let bytes = match fs::read(runtime.join(TUNNEL_PID_FILE)) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    // A legacy bare PID or a corrupt record never authorizes a signal or probe.
    let Ok(saved) = serde_json::from_slice::<Helper>(&bytes) else {
        return Ok(None);
    };
    // The SSM helper itself connects to deliver audit events. It may
    // authenticate its own listener but must never authorize self-termination.
    if saved.pid <= 4 || (rights != 0 && saved.pid == std::process::id()) || saved.port == 0 {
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
    Ok(Some((handle, saved)))
}

pub(super) fn live_port(runtime: &Path) -> Option<u16> {
    verified(runtime, 0)
        .ok()
        .flatten()
        .map(|(_, helper)| helper.port)
}

pub(super) fn live_process(runtime: &Path) -> Option<crate::TunnelProcess> {
    let (_, helper) = verified(runtime, 0).ok()??;
    Some(crate::TunnelProcess {
        pid: helper.pid,
        created: helper.created,
    })
}

/// Match the server half of this exact IPv4 loopback connection. The
/// listening port alone can already have changed hands. Hold the verified
/// process handle across the lookup, rejecting exit and PID reuse.
pub(crate) fn verify_peer(runtime: &Path, stream: &std::net::TcpStream) -> io::Result<()> {
    let denied = || io::Error::from(io::ErrorKind::PermissionDenied);
    let (handle, helper) = verified(runtime, 0)?.ok_or_else(denied)?;
    let (std::net::SocketAddr::V4(local), std::net::SocketAddr::V4(peer)) =
        (stream.local_addr()?, stream.peer_addr()?)
    else {
        return Err(denied());
    };
    if !peer.ip().is_loopback() || peer.port() != helper.port {
        return Err(denied());
    }
    // MIB_TCPTABLE_OWNER_PID consists of a DWORD count followed by rows
    // of six DWORDs. Use aligned storage and validate the OS-provided count.
    let mut bytes = 4096u32;
    for _ in 0..4 {
        if !(4..=16 * 1024 * 1024).contains(&bytes) {
            return Err(denied());
        }
        let mut buf = vec![0u32; (bytes as usize).div_ceil(4)];
        // SAFETY: buf provides at least bytes of writable, DWORD-aligned memory.
        let result = unsafe {
            GetExtendedTcpTable(
                buf.as_mut_ptr().cast(),
                &mut bytes,
                0,
                AF_INET.into(),
                TCP_TABLE_OWNER_PID_CONNECTIONS,
                0,
            )
        };
        if result == ERROR_INSUFFICIENT_BUFFER {
            continue;
        }
        if result != 0 {
            return Err(io::Error::from_raw_os_error(result as i32));
        }
        let count = buf[0] as usize;
        if count > std::mem::size_of_val(&buf[1..]) / size_of::<MIB_TCPROW_OWNER_PID>() {
            return Err(denied());
        }
        // SAFETY: rows are repr(C) structs containing only u32s. The heading
        // is one u32 and the entire slice lies in the initialized allocation.
        let rows = unsafe {
            std::slice::from_raw_parts(buf[1..].as_ptr().cast::<MIB_TCPROW_OWNER_PID>(), count)
        };
        let matches = rows.iter().any(|row| {
            row.dwState == MIB_TCP_STATE_ESTAB as u32
                && row.dwOwningPid == helper.pid
                && row.dwLocalAddr.to_ne_bytes() == peer.ip().octets()
                && row.dwRemoteAddr.to_ne_bytes() == local.ip().octets()
                && u16::from_be(row.dwLocalPort as u16) == peer.port()
                && u16::from_be(row.dwRemotePort as u16) == local.port()
        });
        if matches && !exited(&handle, 0)? {
            return Ok(());
        }
        return Err(denied());
    }
    Err(denied())
}

#[cfg(test)]
pub(crate) fn record_test_listener(runtime: &Path, port: u16) {
    // SAFETY: this pseudo-handle is valid until process termination.
    let handle = unsafe { windows_sys::Win32::System::Threading::GetCurrentProcess() };
    let helper = identify(handle, std::process::id(), port).unwrap();
    fs::write(
        runtime.join(TUNNEL_PID_FILE),
        serde_json::to_vec(&helper).unwrap(),
    )
    .unwrap();
}

pub(super) fn stop(runtime: &Path, ssm: bool) -> io::Result<()> {
    let Some((handle, _)) = verified(runtime, PROCESS_TERMINATE)? else {
        return Ok(());
    };
    if ssm {
        let _ = fs::write(runtime.join("tunnel.stop"), b"1");
        if exited(&handle, super::SSM_STOP_GRACE_MS)? {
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
    fn connected_peer_must_be_the_pinned_process_before_any_hello() {
        use std::io::Read;
        use std::net::{TcpListener, TcpStream};
        let runtime = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        record_test_listener(runtime.path(), addr.port());
        let tcp = TcpStream::connect(addr).unwrap();
        let (accepted, _) = listener.accept().unwrap();
        verify_peer(runtime.path(), &tcp).unwrap();
        drop((tcp, accepted));

        // A valid process record with the right port is insufficient when
        // the connected peer is owned by a different process.
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "machines::windows_tunnel::tests::idle_helper",
            ])
            .spawn()
            .unwrap();
        let record = encode(&child, addr.port()).unwrap();
        fs::write(runtime.path().join(TUNNEL_PID_FILE), record).unwrap();
        let result = crate::DaemonConnection::connect_with_options(
            &runtime.path().join(crate::SOCKET_FILE),
            Some(addr),
            "",
            Some("fixture"),
            Some(std::time::Duration::from_secs(1)),
        );
        stop(runtime.path(), false).unwrap();
        child.wait().unwrap();
        assert!(result
            .err()
            .is_some_and(|e| e.contains("unverified local tunnel peer")));
        let (mut accepted, _) = listener.accept().unwrap();
        assert_eq!(accepted.read(&mut [0]).unwrap(), 0);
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
