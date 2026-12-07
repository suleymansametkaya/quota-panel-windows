//! Provider discovery, hidden subprocess execution, and idle detection.

pub mod antigravity;
pub mod claude;
pub mod codex;

use crate::config::{data_dir, AppConfig};
use crate::model::{now_epoch, ProviderSnapshot, Snapshot};
use crate::quota_io::MAX_JSON_BYTES;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    SetHandleInformation, GENERIC_READ, GENERIC_WRITE, HANDLE, HANDLE_FLAGS, HANDLE_FLAG_INHERIT,
    WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
    InitializeProcThreadAttributeList, ResumeThread, TerminateProcess, UpdateProcThreadAttribute,
    WaitForSingleObject, CREATE_NEW_CONSOLE, CREATE_SUSPENDED, EXTENDED_STARTUPINFO_PRESENT,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
    STARTF_USESHOWWINDOW, STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

/// Searches `PATH` and explicit fallback candidates for an executable file.
pub fn find_binary(
    env_var: Option<&str>,
    names: &[&str],
    fallbacks: &[PathBuf],
) -> Option<PathBuf> {
    if let Some(var) = env_var {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                let p = PathBuf::from(trimmed);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }

    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for name in names {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }

    for fb in fallbacks {
        if fb.is_file() {
            return Some(fb.clone());
        }
    }

    None
}

/// Runs a hidden command with bounded stdout (`MAX_JSON_BYTES`) and a hard timeout.
pub fn run_bounded_command(
    bin: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<(i32, Vec<u8>, u64), String> {
    let start = Instant::now();
    let (child, _, mut stdout) = spawn_hidden(bin, args, false)
        .map_err(|e| format!("Failed to spawn {}: {e}", bin.display()))?;

    let (tx, rx) = mpsc::channel::<Result<Vec<u8>, String>>();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            match stdout.read(&mut chunk) {
                Ok(0) => {
                    let _ = tx.send(Ok(buf));
                    break;
                }
                Ok(n) => {
                    if buf.len() + n > MAX_JSON_BYTES {
                        let _ = tx.send(Err("Provider output exceeds 1 MiB limit".to_string()));
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                Err(e) => {
                    let _ = tx.send(Err(format!("Stdout read error: {e}")));
                    break;
                }
            }
        }
    });

    let deadline = start + timeout;
    let mut output = None;
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| format!("Wait error: {e}"))? {
            break status;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("Command timed out".to_string());
        }
        let interval = remaining.min(Duration::from_millis(20));
        if output.is_some() {
            std::thread::sleep(interval);
            continue;
        }
        match rx.recv_timeout(interval) {
            Ok(res) => output = Some(res?),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err("Stdout reader disconnected".to_string());
            }
        }
    };
    // A descendant can still hold the stdout pipe open after the provider exits.
    drop(child);
    let output = match output {
        Some(output) => output,
        None => rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|e| match e {
                mpsc::RecvTimeoutError::Timeout => "Command timed out".to_string(),
                mpsc::RecvTimeoutError::Disconnected => "Stdout reader disconnected".to_string(),
            })??,
    };

    let elapsed_ms = start.elapsed().as_millis() as u64;
    Ok((status, output, elapsed_ms))
}

/// Ownership of the job keeps the process tree alive for the duration of the query.
struct HiddenProcess {
    _job: OwnedHandle,
    process: OwnedHandle,
}

impl HiddenProcess {
    fn try_wait(&self) -> io::Result<Option<i32>> {
        let process = raw_handle(&self.process);
        unsafe {
            match WaitForSingleObject(process, 0) {
                WAIT_OBJECT_0 => {
                    let mut code = 0;
                    GetExitCodeProcess(process, &mut code)?;
                    Ok(Some(code as i32))
                }
                WAIT_TIMEOUT => Ok(None),
                _ => Err(io::Error::last_os_error()),
            }
        }
    }
}

/// Launches a provider in its own kill-on-close job from a neutral working directory.
fn spawn_hidden(
    bin: &Path,
    args: &[&str],
    pipe_stdin: bool,
) -> io::Result<(HiddenProcess, Option<File>, File)> {
    let (application, mut command_line) = hidden_command_line(bin, args)?;
    let directory = wide_nul(provider_working_directory()?.as_os_str())?;
    let security = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        bInheritHandle: true.into(),
        ..Default::default()
    };

    unsafe {
        let job = OwnedHandle::from_raw_handle(CreateJobObjectW(None, PCWSTR::null())?.0);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            raw_handle(&job),
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&limits).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )?;

        let nul = OwnedHandle::from_raw_handle(
            CreateFileW(
                w!("NUL"),
                (GENERIC_READ | GENERIC_WRITE).0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                Some(&security),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )?
            .0,
        );
        let (stdout_read, stdout_write) = inherited_pipe(&security, true)?;
        let stdin = pipe_stdin
            .then(|| inherited_pipe(&security, false))
            .transpose()?;
        let stdout_handle = raw_handle(&stdout_write);
        let nul_handle = raw_handle(&nul);
        let stdin_handle = stdin
            .as_ref()
            .map_or(nul_handle, |(read, _)| raw_handle(read));
        let handles = [stdout_handle, nul_handle, stdin_handle];

        // Providers can spawn concurrently, so restrict inheritance to this child's handles.
        let attributes = ProcessAttributes::new(&handles[..2 + usize::from(pipe_stdin)])?;
        let startup = STARTUPINFOEXW {
            StartupInfo: STARTUPINFOW {
                cb: size_of::<STARTUPINFOEXW>() as u32,
                dwFlags: STARTF_USESHOWWINDOW | STARTF_USESTDHANDLES,
                wShowWindow: SW_HIDE.0 as u16,
                hStdInput: stdin_handle,
                hStdOutput: stdout_handle,
                hStdError: nul_handle,
                ..Default::default()
            },
            lpAttributeList: attributes.list,
        };
        let mut info = PROCESS_INFORMATION::default();
        CreateProcessW(
            PCWSTR(application.as_ptr()),
            Some(PWSTR(command_line.as_mut_ptr())),
            None,
            None,
            true,
            // Give descendants a console to inherit without showing a window.
            // STARTF_USESHOWWINDOW and SW_HIDE apply from the moment it is created.
            CREATE_NEW_CONSOLE | CREATE_SUSPENDED | EXTENDED_STARTUPINFO_PRESENT,
            None,
            PCWSTR(directory.as_ptr()),
            &startup.StartupInfo,
            &mut info,
        )?;

        let process = OwnedHandle::from_raw_handle(info.hProcess.0);
        let thread = OwnedHandle::from_raw_handle(info.hThread.0);
        // Attach before any provider code can run and spawn a descendant.
        if let Err(error) = AssignProcessToJobObject(raw_handle(&job), info.hProcess) {
            let _ = TerminateProcess(info.hProcess, 1);
            return Err(error.into());
        }
        if ResumeThread(raw_handle(&thread)) == u32::MAX {
            return Err(io::Error::last_os_error());
        }
        Ok((
            HiddenProcess { _job: job, process },
            stdin.map(|(_, write)| File::from(write)),
            File::from(stdout_read),
        ))
    }
}

fn provider_working_directory() -> io::Result<PathBuf> {
    let directory = data_dir();
    if directory.is_absolute() && std::fs::create_dir_all(&directory).is_ok() {
        return Ok(directory);
    }
    let directory = std::env::temp_dir();
    if directory.is_absolute() && directory.is_dir() {
        Ok(directory)
    } else {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "No provider working directory",
        ))
    }
}

fn windows_system_directory() -> io::Result<PathBuf> {
    let mut buffer = vec![0; 260];
    loop {
        let length = unsafe { GetSystemDirectoryW(Some(&mut buffer)) } as usize;
        if length == 0 {
            return Err(io::Error::last_os_error());
        }
        if length < buffer.len() {
            return Ok(PathBuf::from(OsString::from_wide(&buffer[..length])));
        }
        buffer.resize(length + 1, 0);
    }
}

fn hidden_command_line(bin: &Path, args: &[&str]) -> io::Result<(Vec<u16>, Vec<u16>)> {
    let bin = std::path::absolute(bin)?;
    let is_batch = bin
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"));
    let application = if is_batch {
        windows_system_directory()?.join("cmd.exe")
    } else {
        bin.clone()
    };
    let mut command = Vec::new();
    append_windows_arg(&mut command, application.as_os_str());
    if is_batch {
        command.extend(" /D /V:OFF /S /C \"".encode_utf16());
        append_batch_arg(&mut command, bin.as_os_str())?;
        for arg in args {
            command.push(b' ' as u16);
            append_batch_arg(&mut command, OsStr::new(arg))?;
        }
        command.push(b'"' as u16);
    } else {
        for arg in args {
            command.push(b' ' as u16);
            append_windows_arg(&mut command, OsStr::new(arg));
        }
    }
    terminate_wide(&mut command)?;
    Ok((wide_nul(application.as_os_str())?, command))
}

fn append_windows_arg(command: &mut Vec<u16>, arg: &OsStr) {
    const QUOTE: u16 = b'"' as u16;
    const BACKSLASH: u16 = b'\\' as u16;
    command.push(QUOTE);
    let mut backslashes = 0;
    for unit in arg.encode_wide() {
        if unit == BACKSLASH {
            backslashes += 1;
            continue;
        }
        let count = if unit == QUOTE {
            backslashes * 2 + 1
        } else {
            backslashes
        };
        command.extend(std::iter::repeat_n(BACKSLASH, count));
        command.push(unit);
        backslashes = 0;
    }
    command.extend(std::iter::repeat_n(BACKSLASH, backslashes * 2));
    command.push(QUOTE);
}

fn append_batch_arg(command: &mut Vec<u16>, arg: &OsStr) -> io::Result<()> {
    command.push(b'"' as u16);
    for unit in arg.encode_wide() {
        match unit {
            0x22 | 0x0A | 0x0D => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Invalid batch argument",
                ));
            }
            // cmd leaves the first percent literal and expands the zero-length substring.
            0x25 => command.extend("%%cd:~,0%".encode_utf16()),
            _ => command.push(unit),
        }
    }
    command.push(b'"' as u16);
    Ok(())
}

fn wide_nul(value: &OsStr) -> io::Result<Vec<u16>> {
    let mut value = value.encode_wide().collect();
    terminate_wide(&mut value)?;
    Ok(value)
}

fn terminate_wide(value: &mut Vec<u16>) -> io::Result<()> {
    if value.contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Embedded NUL"));
    }
    value.push(0);
    Ok(())
}

fn raw_handle(handle: &OwnedHandle) -> HANDLE {
    HANDLE(handle.as_raw_handle())
}

unsafe fn inherited_pipe(
    security: &SECURITY_ATTRIBUTES,
    parent_reads: bool,
) -> io::Result<(OwnedHandle, OwnedHandle)> {
    let mut read = HANDLE::default();
    let mut write = HANDLE::default();
    CreatePipe(&mut read, &mut write, Some(security), 0)?;
    let reader = OwnedHandle::from_raw_handle(read.0);
    let writer = OwnedHandle::from_raw_handle(write.0);
    let parent = if parent_reads { read } else { write };
    SetHandleInformation(parent, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0))?;
    Ok((reader, writer))
}

struct ProcessAttributes {
    list: LPPROC_THREAD_ATTRIBUTE_LIST,
    _storage: Vec<usize>,
}

impl ProcessAttributes {
    unsafe fn new(handles: &[HANDLE]) -> io::Result<Self> {
        let mut size = 0;
        let _ = InitializeProcThreadAttributeList(None, 1, None, &mut size);
        let mut storage = vec![0usize; size.div_ceil(size_of::<usize>())];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(storage.as_mut_ptr().cast());
        InitializeProcThreadAttributeList(Some(list), 1, None, &mut size)?;
        let attributes = Self {
            list,
            _storage: storage,
        };
        UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            Some(handles.as_ptr().cast()),
            size_of_val(handles),
            None,
            None,
        )?;
        Ok(attributes)
    }
}

impl Drop for ProcessAttributes {
    fn drop(&mut self) {
        unsafe { DeleteProcThreadAttributeList(self.list) };
    }
}

/// Returns true if the user has been idle (no keyboard/mouse input) for more than `threshold_secs`.
#[cfg(windows)]
pub fn is_user_idle(threshold_secs: u64) -> bool {
    use windows::Win32::System::SystemInformation::GetTickCount64;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

    unsafe {
        let mut lii = LASTINPUTINFO {
            cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        if !GetLastInputInfo(&mut lii).as_bool() {
            return false;
        }
        let now_ticks = GetTickCount64();
        let last_ticks = lii.dwTime as u64;
        // Handle 32-bit tick wraparound gracefully by comparing low 32 bits.
        let now_32 = (now_ticks & 0xFFFF_FFFF) as u32;
        let idle_ms = now_32.wrapping_sub(lii.dwTime) as u64;
        let _ = last_ticks;
        idle_ms >= threshold_secs * 1000
    }
}

#[cfg(not(windows))]
pub fn is_user_idle(_threshold_secs: u64) -> bool {
    false
}

/// Reads existing quota files without discovering or launching provider executables.
pub fn load_cached_snapshot(cfg: &AppConfig) -> Snapshot {
    let en = cfg.is_english();
    let providers = [
        cfg.show_codex.then(|| codex::load_cached(en)).flatten(),
        cfg.show_claude.then(|| claude::load_cached(en)).flatten(),
        cfg.show_antigravity.then(|| antigravity::load_cached(en)).flatten(),
    ]
    .into_iter()
    .flatten()
    .collect();
    Snapshot {
        updated_at: now_epoch(),
        providers,
    }
}

/// Refreshes enabled providers in order, using parallel workers for explicit refreshes.
pub fn collect_snapshot(cfg: &AppConfig, force_refresh: bool) -> Snapshot {
    type FetchProvider = fn(bool, bool) -> ProviderSnapshot;
    let providers: [(bool, FetchProvider); 3] = [
        (cfg.show_codex, |en, _| codex::fetch(en)),
        (cfg.show_claude, |en, _| claude::fetch(en)),
        (cfg.show_antigravity, antigravity::fetch),
    ];
    let enabled = providers
        .into_iter()
        .filter_map(|(show, fetch)| show.then_some(fetch));
    let en = cfg.is_english();
    let providers = if force_refresh {
        std::thread::scope(|scope| {
            let workers: Vec<_> = enabled
                .map(|fetch| scope.spawn(move || fetch(en, true)))
                .collect();
            workers
                .into_iter()
                .filter_map(|worker| worker.join().ok())
                .collect()
        })
    } else {
        enabled.map(|fetch| fetch(en, false)).collect()
    };

    Snapshot {
        updated_at: now_epoch(),
        providers,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};

    #[test]
    fn hidden_process_uses_neutral_cwd_and_kills_descendants_on_drop() {
        let powershell = windows_system_directory()
            .unwrap()
            .join(r"WindowsPowerShell\v1.0\powershell.exe");
        let directory = provider_working_directory().unwrap();
        let directory = directory.to_str().unwrap().replace('\'', "''");
        let script = format!(
            r#"
            $ErrorActionPreference = 'Stop'
            $start = New-Object Diagnostics.ProcessStartInfo
            $start.FileName = [Diagnostics.Process]::GetCurrentProcess().MainModule.FileName
            $start.Arguments = '-NoProfile -NonInteractive -Command Start-Sleep -Seconds 60'
            $start.UseShellExecute = $false
            $start.CreateNoWindow = $true
            $descendant = [Diagnostics.Process]::Start($start)
            [Console]::WriteLine([Environment]::CurrentDirectory -eq '{directory}')
            [Console]::WriteLine($descendant.Id)
            [Console]::WriteLine([Console]::ReadLine())
            $null = [Console]::ReadLine()
            "#
        );
        let args = ["-NoProfile", "-NonInteractive", "-Command", &script];
        let (process, stdin, stdout) = spawn_hidden(&powershell, &args, true).unwrap();
        let mut stdin = stdin.unwrap();
        writeln!(stdin, "quota-panel").unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let lines = BufReader::new(stdout)
                .lines()
                .take(3)
                .collect::<io::Result<Vec<_>>>();
            let _ = tx.send(lines);
        });
        let lines = rx.recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
        assert_eq!(lines[0], "True");
        assert_eq!(lines[2], "quota-panel");
        let pid = lines[1].parse().unwrap();
        let descendant = unsafe {
            OwnedHandle::from_raw_handle(OpenProcess(PROCESS_SYNCHRONIZE, false, pid).unwrap().0)
        };
        assert_eq!(
            unsafe { WaitForSingleObject(raw_handle(&descendant), 0) },
            WAIT_TIMEOUT
        );
        drop(process);
        assert_eq!(
            unsafe { WaitForSingleObject(raw_handle(&descendant), 5_000) },
            WAIT_OBJECT_0
        );
    }
}
