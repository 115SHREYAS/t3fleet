use super::*;
use std::{
    ffi::OsString,
    os::windows::{ffi::OsStringExt, io::AsRawHandle},
    path::PathBuf,
    ptr::null_mut,
    sync::Arc,
    time::Duration,
};
use t3fleet_core::Coordinator;
use tokio::{
    net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions},
    time::{sleep, timeout},
};
use windows_sys::Win32::{
    Foundation::*,
    Security::{Authorization::*, *},
    System::{Pipes::*, Threading::*},
};

fn checked(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
struct Owned(HANDLE);
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}
fn sid(process: HANDLE) -> io::Result<String> {
    // TokenUser lives in the aligned buffer until conversion completes.
    unsafe {
        let mut handle = null_mut();
        checked(OpenProcessToken(process, TOKEN_QUERY, &mut handle))?;
        let token = Owned(handle);
        let mut data = [0usize; 128];
        let mut size = 0;
        checked(GetTokenInformation(
            token.0,
            TokenUser,
            data.as_mut_ptr().cast(),
            std::mem::size_of_val(&data) as u32,
            &mut size,
        ))?;
        let user = &*data.as_ptr().cast::<TOKEN_USER>();
        let mut ptr = null_mut();
        checked(ConvertSidToStringSidW(user.User.Sid, &mut ptr))?;
        let mut len = 0;
        while *ptr.add(len) != 0 {
            len += 1
        }
        let id = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
        LocalFree(ptr.cast());
        Ok(id)
    }
}
fn user() -> io::Result<String> {
    sid(unsafe { GetCurrentProcess() })
}
fn name() -> io::Result<String> {
    Ok(format!(r"\\.\pipe\T3Fleet-v1-{}", user()?))
}
fn authenticate(handle: HANDLE, server: Option<&Path>) -> io::Result<()> {
    unsafe {
        let mut pid = 0;
        checked(if server.is_some() {
            GetNamedPipeServerProcessId(handle, &mut pid)
        } else {
            GetNamedPipeClientProcessId(handle, &mut pid)
        })?;
        let process = Owned(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid));
        if process.0.is_null() {
            return Err(io::Error::last_os_error());
        }
        if sid(process.0)? != user()? {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if let Some(expected) = server {
            let mut image = vec![0u16; 32768];
            let mut size = image.len() as u32;
            checked(QueryFullProcessImageNameW(
                process.0,
                0,
                image.as_mut_ptr(),
                &mut size,
            ))?;
            let actual = PathBuf::from(OsString::from_wide(&image[..size as usize]));
            if actual.canonicalize()? != expected.canonicalize()? {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        }
    }
    Ok(())
}
fn create(path: String, first: bool) -> io::Result<NamedPipeServer> {
    let acl: Vec<u16> = format!("D:P(A;;GA;;;{})\0", user()?)
        .encode_utf16()
        .collect();
    // Security descriptor is copied by CreateNamedPipeW. No inherited ACL or remote clients.
    unsafe {
        let mut ptr = null_mut();
        checked(ConvertStringSecurityDescriptorToSecurityDescriptorW(
            acl.as_ptr(),
            1,
            &mut ptr,
            null_mut(),
        ))?;
        let mut sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: ptr,
            bInheritHandle: 0,
        };
        let result = ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(
                path,
                (&mut sa as *mut SECURITY_ATTRIBUTES).cast(),
            );
        LocalFree(ptr);
        result
    }
}
pub struct Listener {
    server: NamedPipeServer,
    // Reserve the earlier coordinator's endpoint so it cannot issue a second wake.
    _legacy_guard: NamedPipeServer,
}
impl Listener {
    /// Acquire before opening SQLite or running recovery. Keep one pipe instance alive at all times.
    pub fn bind() -> io::Result<Self> {
        let legacy = format!(r"\\.\pipe\T3Wake-v1-{}", user()?);
        Ok(Self {
            _legacy_guard: create(legacy, true).map_err(|e| {
                io::Error::new(e.kind(), format!("Cannot reserve the previous coordinator pipe. Quit T3 Wake before starting T3 Fleet. {e}"))
            })?,
            server: create(name()?, true)?,
        })
    }
    pub async fn serve(self, core: Arc<Coordinator>) -> io::Result<()> {
        let mut server = self.server;
        let _legacy_guard = self._legacy_guard;
        let slots = Arc::new(tokio::sync::Semaphore::new(32));
        loop {
            server.connect().await?;
            let connected = std::mem::replace(&mut server, create(name()?, false)?);
            if authenticate(connected.as_raw_handle(), None).is_err() {
                continue;
            }
            let Ok(slot) = slots.clone().try_acquire_owned() else {
                continue;
            };
            let c = core.clone();
            tokio::spawn(async move {
                let _slot = slot;
                let _ = timeout(Duration::from_secs(4), handle(connected, &c)).await;
            });
        }
    }
}

pub async fn call(call: Call) -> io::Result<Reply> {
    let exe = std::env::current_exe()?.with_file_name("t3fleet.exe");
    let path = name()?;
    let mut launched = false;
    for _ in 0..80 {
        match ClientOptions::new().security_qos_flags(0).open(&path) {
            Ok(client) => {
                authenticate(client.as_raw_handle(), Some(&exe))?;
                return timeout(Duration::from_secs(5), exchange(client, call)).await?;
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                if !launched {
                    use std::os::windows::process::CommandExt;
                    use std::process::{Command, Stdio};
                    Command::new(&exe)
                        .arg("--background")
                        .creation_flags(CREATE_NO_WINDOW)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()?;
                    launched = true;
                }
            }
            Err(err) if err.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => (),
            Err(err) => return Err(err),
        }
        sleep(Duration::from_millis(125)).await;
    }
    Err(io::ErrorKind::TimedOut.into())
}
