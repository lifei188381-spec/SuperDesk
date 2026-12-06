//! 远程终端用的伪终端：macOS 用 openpty，Windows 用 ConPTY（Win10 1809+），没有 ConPTY 的系统（Win7 等）退回管道模式。
//!
//! 对外只有 `spawn` 和 `Proc`：起一个 shell，返回读输出的一端；写输入、改窗口大小、结束进程都走 `Proc`。
//! `Proc` 被丢掉时整棵进程树一起清理（macOS 给进程组发 SIGHUP/SIGKILL，Windows 关作业对象）。
use std::io::Read;

/// 终端的工作方式：pty（macOS）/ conpty / pipe（没有 ConPTY 时的降级：没有回显和全屏程序，由我们模拟行编辑）
pub type Mode = &'static str;

pub struct Spawned {
    pub proc: Proc,
    pub reader: Box<dyn Read + Send>,
    pub mode: Mode,
    /// 实际启动的程序（给控制端和操作记录显示）
    pub title: String,
}

/// 这台机器可选的 shell：(编号, 显示名)。第一项是默认
pub fn shells() -> Vec<(&'static str, String)> {
    sys::shells()
}

pub fn spawn(shell: &str, cols: u16, rows: u16) -> Result<Spawned, String> {
    sys::spawn(shell, cols.clamp(2, 1000), rows.clamp(2, 500))
}

pub use sys::Proc;

// ======================================================================
// macOS / 其他 Unix
// ======================================================================
#[cfg(unix)]
mod sys {
    use super::Spawned;
    use std::fs::File;
    use std::io::Write;
    use std::os::fd::{FromRawFd, RawFd};
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::sync::Mutex;

    pub struct Proc {
        pid: i32,
        master: RawFd,
        writer: Mutex<File>,
        child: Mutex<Option<std::process::Child>>,
        killed: std::sync::atomic::AtomicBool,
    }

    /// 用户的登录 shell：环境变量里的 SHELL，没有就查用户数据库
    fn login_shell() -> String {
        if let Ok(s) = std::env::var("SHELL") {
            if !s.is_empty() && std::path::Path::new(&s).exists() {
                return s;
            }
        }
        unsafe {
            let pw = libc::getpwuid(libc::getuid());
            if !pw.is_null() && !(*pw).pw_shell.is_null() {
                if let Ok(s) = std::ffi::CStr::from_ptr((*pw).pw_shell).to_str() {
                    if !s.is_empty() {
                        return s.to_string();
                    }
                }
            }
        }
        "/bin/zsh".into()
    }

    pub fn shells() -> Vec<(&'static str, String)> {
        let def = login_shell();
        let mut v = vec![("default", format!("默认（{}）", def.rsplit('/').next().unwrap_or(&def)))];
        for (id, p) in [("zsh", "/bin/zsh"), ("bash", "/bin/bash")] {
            if std::path::Path::new(p).exists() && p != def {
                v.push((id, id.to_string()));
            }
        }
        v
    }

    pub fn spawn(shell: &str, cols: u16, rows: u16) -> Result<Spawned, String> {
        let path = match shell {
            "zsh" => "/bin/zsh".to_string(),
            "bash" => "/bin/bash".to_string(),
            _ => login_shell(),
        };
        let name = path.rsplit('/').next().unwrap_or("sh").to_string();
        let (mut master, mut slave): (RawFd, RawFd) = (-1, -1);
        let mut ws = libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
        if unsafe { libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null_mut(), &mut ws) } != 0 {
            return Err(format!("创建伪终端失败：{}", std::io::Error::last_os_error()));
        }
        unsafe {
            libc::fcntl(master, libc::F_SETFD, libc::FD_CLOEXEC);
            libc::fcntl(slave, libc::F_SETFD, libc::FD_CLOEXEC);
        }
        let slave_file = unsafe { File::from_raw_fd(slave) };
        let stdio = |f: &File| f.try_clone().map(Stdio::from).map_err(|e| e.to_string());
        let home = dirs::home_dir().unwrap_or_else(|| "/".into());
        let mut cmd = Command::new(&path);
        // 前面带 “-” 的程序名：让 shell 按登录 shell 启动，读用户的 .zprofile 等，PATH 和平时打开“终端”一样
        cmd.arg0(format!("-{name}"))
            .current_dir(&home)
            .stdin(stdio(&slave_file)?)
            .stdout(stdio(&slave_file)?)
            .stderr(stdio(&slave_file)?)
            .env("TERM", "xterm-256color")
            .env("COLORTERM", "truecolor")
            .env("TERM_PROGRAM", "SuperDesk");
        // 由 launchd 拉起的被控端环境里一般没有语言设置，不设的话中文文件名、中文输出会变成问号
        if std::env::var_os("LANG").is_none() && std::env::var_os("LC_ALL").is_none() {
            cmd.env("LANG", "zh_CN.UTF-8");
        }
        for (k, _) in std::env::vars_os() {
            if k.to_string_lossy().starts_with("SUPERDESK_") {
                cmd.env_remove(k);
            }
        }
        unsafe {
            cmd.pre_exec(|| {
                // 新会话 + 把伪终端设为控制终端：Ctrl+C、作业控制、全屏程序才正常
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = cmd.spawn().map_err(|e| {
            unsafe { libc::close(master) };
            format!("启动 {path} 失败：{e}")
        })?;
        drop(slave_file);
        let pid = child.id() as i32;
        let reader = unsafe { File::from_raw_fd(libc::dup(master)) };
        let writer = unsafe { File::from_raw_fd(libc::dup(master)) };
        Ok(Spawned {
            proc: Proc { pid, master, writer: Mutex::new(writer), child: Mutex::new(Some(child)), killed: Default::default() },
            reader: Box::new(reader),
            mode: "pty",
            title: name,
        })
    }

    impl Proc {
        pub fn write(&self, data: &[u8]) -> std::io::Result<()> {
            self.writer.lock().unwrap().write_all(data)
        }
        pub fn resize(&self, cols: u16, rows: u16) {
            let ws = libc::winsize { ws_row: rows.clamp(2, 500), ws_col: cols.clamp(2, 1000), ws_xpixel: 0, ws_ypixel: 0 };
            unsafe { libc::ioctl(self.master, libc::TIOCSWINSZ, &ws) };
        }
        pub fn pid(&self) -> u32 {
            self.pid as u32
        }
        /// 等进程结束（阻塞），返回退出码。只能调一次
        pub fn wait(&self) -> i32 {
            let child = self.child.lock().unwrap().take();
            match child {
                Some(mut c) => c.wait().ok().and_then(|s| s.code().or_else(|| {
                    use std::os::unix::process::ExitStatusExt;
                    s.signal().map(|n| 128 + n)
                })).unwrap_or(-1),
                None => -1,
            }
        }
    }

    impl Proc {
        /// 结束整个终端：shell 是新会话的组长，进程组号就是它的 pid。整组先挂断，3 秒后还在就强杀。可以重复调
        pub fn kill(&self) {
            if self.killed.swap(true, std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            let pid = self.pid;
            unsafe {
                libc::kill(-pid, libc::SIGHUP);
                libc::kill(pid, libc::SIGHUP);
            }
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(3));
                unsafe {
                    libc::kill(-pid, libc::SIGKILL);
                }
            });
        }
    }

    impl Drop for Proc {
        fn drop(&mut self) {
            self.kill();
            unsafe { libc::close(self.master) };
        }
    }
}

// ======================================================================
// Windows
// ======================================================================
#[cfg(windows)]
mod sys {
    use super::Spawned;
    use std::fs::File;
    use std::io::Write;
    use std::os::windows::io::FromRawHandle;
    use std::sync::{Mutex, OnceLock};
    use windows::core::{s, w, HRESULT, PCWSTR, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT, HANDLE_FLAGS};
    use windows::Win32::Security::SECURITY_ATTRIBUTES;
    use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::Win32::System::Pipes::CreatePipe;
    use windows::Win32::System::RemoteDesktop::{ProcessIdToSessionId, WTSQueryUserToken};
    use windows::Win32::System::Threading::{
        CreateProcessAsUserW, CreateProcessW, DeleteProcThreadAttributeList, GetCurrentProcessId, GetExitCodeProcess,
        InitializeProcThreadAttributeList, ResumeThread, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
        CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT, INFINITE,
        LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, STARTF_USESTDHANDLES,
        STARTUPINFOEXW, STARTUPINFOW,
    };
    use windows::Win32::UI::Shell::GetUserProfileDirectoryW;

    /// 句柄包一层，好在线程之间传
    struct H(HANDLE);
    unsafe impl Send for H {}
    unsafe impl Sync for H {}
    impl Drop for H {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    // ConPTY 的三个函数按名字动态取：直接引用的话，程序在 Windows 7 / 老版本 Windows 10 上会因为找不到入口而根本启动不了
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Coord {
        x: i16,
        y: i16,
    }
    type CreatePc = unsafe extern "system" fn(Coord, HANDLE, HANDLE, u32, *mut isize) -> HRESULT;
    type ResizePc = unsafe extern "system" fn(isize, Coord) -> HRESULT;
    type ClosePc = unsafe extern "system" fn(isize);
    struct ConPty {
        create: CreatePc,
        resize: ResizePc,
        close: ClosePc,
    }
    fn conpty() -> Option<&'static ConPty> {
        static API: OnceLock<Option<ConPty>> = OnceLock::new();
        API.get_or_init(|| unsafe {
            if std::env::var_os("SUPERDESK_TERM_PIPE").is_some() {
                return None; // 自测用：强制走管道模式
            }
            let m = LoadLibraryW(w!("kernel32.dll")).ok()?;
            let c = GetProcAddress(m, s!("CreatePseudoConsole"))?;
            let r = GetProcAddress(m, s!("ResizePseudoConsole"))?;
            let x = GetProcAddress(m, s!("ClosePseudoConsole"))?;
            Some(ConPty { create: std::mem::transmute(c), resize: std::mem::transmute(r), close: std::mem::transmute(x) })
        })
        .as_ref()
    }

    pub struct Proc {
        pid: u32,
        process: std::sync::Arc<H>,
        /// 作业对象：关掉时整棵进程树一起结束
        job: Mutex<Option<H>>,
        hpc: Mutex<Option<isize>>,
        writer: Mutex<File>,
    }

    fn sysdir() -> String {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        format!("{root}\\System32")
    }
    fn powershell() -> String {
        format!("{}\\WindowsPowerShell\\v1.0\\powershell.exe", sysdir())
    }
    fn pwsh() -> Option<String> {
        let pf = std::env::var("ProgramFiles").unwrap_or_else(|_| "C:\\Program Files".into());
        let p = format!("{pf}\\PowerShell\\7\\pwsh.exe");
        std::path::Path::new(&p).exists().then_some(p)
    }

    pub fn shells() -> Vec<(&'static str, String)> {
        let mut v = Vec::new();
        if std::path::Path::new(&powershell()).exists() {
            v.push(("powershell", "PowerShell".to_string()));
        }
        v.push(("cmd", "命令提示符（CMD）".to_string()));
        if pwsh().is_some() {
            v.push(("pwsh", "PowerShell 7".to_string()));
        }
        if conpty().is_none() {
            // 管道模式下 PowerShell 的交互很别扭，把 CMD 放到默认
            v.sort_by_key(|(id, _)| *id != "cmd");
        }
        v
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// 以 SYSTEM 身份运行（服务拉起的工作进程）时，取本会话登录用户的令牌：终端必须以那个用户的身份开，不能给出 SYSTEM 权限的 shell
    fn user_token() -> Result<Option<H>, String> {
        if !crate::winutil::is_system() {
            return Ok(None);
        }
        unsafe {
            let mut session = 0u32;
            ProcessIdToSessionId(GetCurrentProcessId(), &mut session).map_err(|e| format!("取会话号失败：{e}"))?;
            let mut tok = HANDLE::default();
            WTSQueryUserToken(session, &mut tok)
                .map_err(|_| "这台电脑当前没有已登录的用户（停在登录界面或锁屏前没有人登录过），无法以用户身份打开终端".to_string())?;
            Ok(Some(H(tok)))
        }
    }

    fn profile_dir(tok: Option<&H>) -> String {
        if let Some(t) = tok {
            unsafe {
                let mut buf = vec![0u16; 520];
                let mut n = buf.len() as u32;
                if GetUserProfileDirectoryW(t.0, Some(PWSTR(buf.as_mut_ptr())), &mut n).is_ok() {
                    let len = buf.iter().position(|&c| c == 0).unwrap_or(0);
                    return String::from_utf16_lossy(&buf[..len]);
                }
            }
        }
        std::env::var("USERPROFILE").unwrap_or_else(|_| "C:\\".into())
    }

    fn pipe(inherit: bool) -> Result<(HANDLE, HANDLE), String> {
        let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: std::ptr::null_mut(), bInheritHandle: inherit.into() };
        let (mut r, mut w) = (HANDLE::default(), HANDLE::default());
        unsafe { CreatePipe(&mut r, &mut w, Some(&sa), 0) }.map_err(|e| format!("创建管道失败：{e}"))?;
        Ok((r, w))
    }

    pub fn spawn(shell: &str, cols: u16, rows: u16) -> Result<Spawned, String> {
        let con = conpty();
        let (exe, title, args) = match shell {
            "cmd" => (format!("{}\\cmd.exe", sysdir()), "CMD", if con.is_some() { String::new() } else { " /k chcp 65001 >nul".into() }),
            "pwsh" => (pwsh().ok_or("这台电脑没有装 PowerShell 7")?, "PowerShell 7", " -NoLogo".into()),
            _ if std::path::Path::new(&powershell()).exists() => (powershell(), "PowerShell", " -NoLogo".into()),
            _ => (format!("{}\\cmd.exe", sysdir()), "CMD", String::new()),
        };
        let tok = user_token()?;
        let cwd = profile_dir(tok.as_ref());
        let mut cmdline = wide(&format!("\"{exe}\"{args}"));
        let wcwd = wide(&cwd);
        let desktop = wide("winsta0\\default");

        unsafe {
            // 用户的环境变量（PATH、USERPROFILE、TEMP 等），不然 shell 里拿到的是 SYSTEM 的
            let mut env: *mut core::ffi::c_void = std::ptr::null_mut();
            let have_env = match &tok {
                Some(t) => CreateEnvironmentBlock(&mut env, Some(t.0), false).is_ok(),
                None => false,
            };
            let job = CreateJobObjectW(None, PCWSTR::null()).ok().map(H);
            if let Some(j) = &job {
                let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let _ = SetInformationJobObject(j.0, JobObjectExtendedLimitInformation, &info as *const _ as *const _, std::mem::size_of_val(&info) as u32);
            }
            let mut flags = CREATE_UNICODE_ENVIRONMENT | CREATE_SUSPENDED;
            let mut pi = PROCESS_INFORMATION::default();
            let mut hpc: Option<isize> = None;
            let (reader, writer, mode);
            let created;
            let mut attr_buf: Vec<u8> = Vec::new();

            if let Some(con) = con {
                let (in_r, in_w) = pipe(false)?;
                let (out_r, out_w) = pipe(false)?;
                let mut h: isize = 0;
                let hr = (con.create)(Coord { x: cols as i16, y: rows as i16 }, in_r, out_w, 0, &mut h);
                // 伪终端自己复制了这两头，我们手里的可以关了
                let _ = CloseHandle(in_r);
                let _ = CloseHandle(out_w);
                if hr.is_err() {
                    let _ = CloseHandle(in_w);
                    let _ = CloseHandle(out_r);
                    return Err(format!("创建伪终端失败：{hr:?}"));
                }
                hpc = Some(h);
                let mut size = 0usize;
                let _ = InitializeProcThreadAttributeList(None, 1, None, &mut size);
                attr_buf = vec![0u8; size];
                let list = LPPROC_THREAD_ATTRIBUTE_LIST(attr_buf.as_mut_ptr() as *mut _);
                InitializeProcThreadAttributeList(Some(list), 1, None, &mut size).map_err(|e| e.to_string())?;
                UpdateProcThreadAttribute(list, 0, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize, Some(h as *const core::ffi::c_void), std::mem::size_of::<isize>(), None, None)
                    .map_err(|e| e.to_string())?;
                let mut si = STARTUPINFOEXW::default();
                si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
                si.StartupInfo.lpDesktop = PWSTR(desktop.as_ptr() as *mut _);
                si.lpAttributeList = list;
                flags |= EXTENDED_STARTUPINFO_PRESENT;
                let sip = &si.StartupInfo as *const STARTUPINFOW;
                created = match &tok {
                    Some(t) => CreateProcessAsUserW(Some(t.0), PCWSTR::null(), Some(PWSTR(cmdline.as_mut_ptr())), None, None, false, flags, have_env.then_some(env as *const _), PCWSTR(wcwd.as_ptr()), sip, &mut pi),
                    None => CreateProcessW(PCWSTR::null(), Some(PWSTR(cmdline.as_mut_ptr())), None, None, false, flags, None, PCWSTR(wcwd.as_ptr()), sip, &mut pi),
                };
                DeleteProcThreadAttributeList(list);
                reader = File::from_raw_handle(out_r.0 as _);
                writer = File::from_raw_handle(in_w.0 as _);
                mode = "conpty";
            } else {
                // 管道模式：子进程的标准输入输出接到两根匿名管道上
                let (in_r, in_w) = pipe(true)?;
                let (out_r, out_w) = pipe(true)?;
                let _ = SetHandleInformation(in_w, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0));
                let _ = SetHandleInformation(out_r, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0));
                let mut si = STARTUPINFOW::default();
                si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
                si.lpDesktop = PWSTR(desktop.as_ptr() as *mut _);
                si.dwFlags = STARTF_USESTDHANDLES;
                si.hStdInput = in_r;
                si.hStdOutput = out_w;
                si.hStdError = out_w;
                flags |= CREATE_NO_WINDOW;
                created = match &tok {
                    Some(t) => CreateProcessAsUserW(Some(t.0), PCWSTR::null(), Some(PWSTR(cmdline.as_mut_ptr())), None, None, true, flags, have_env.then_some(env as *const _), PCWSTR(wcwd.as_ptr()), &si, &mut pi),
                    None => CreateProcessW(PCWSTR::null(), Some(PWSTR(cmdline.as_mut_ptr())), None, None, true, flags, None, PCWSTR(wcwd.as_ptr()), &si, &mut pi),
                };
                let _ = CloseHandle(in_r);
                let _ = CloseHandle(out_w);
                reader = File::from_raw_handle(out_r.0 as _);
                writer = File::from_raw_handle(in_w.0 as _);
                mode = "pipe";
            }
            drop(attr_buf);
            if have_env {
                let _ = DestroyEnvironmentBlock(env);
            }
            if let Err(e) = created {
                if let (Some(h), Some(con)) = (hpc, con) {
                    (con.close)(h);
                }
                return Err(format!("启动 {title} 失败：{e}"));
            }
            if let Some(j) = &job {
                let _ = AssignProcessToJobObject(j.0, pi.hProcess);
            }
            ResumeThread(pi.hThread);
            let _ = CloseHandle(pi.hThread);
            Ok(Spawned {
                proc: Proc { pid: pi.dwProcessId, process: std::sync::Arc::new(H(pi.hProcess)), job: Mutex::new(job), hpc: Mutex::new(hpc), writer: Mutex::new(writer) },
                reader: Box::new(reader),
                mode,
                title: title.to_string(),
            })
        }
    }

    impl Proc {
        pub fn write(&self, data: &[u8]) -> std::io::Result<()> {
            self.writer.lock().unwrap().write_all(data)
        }
        pub fn resize(&self, cols: u16, rows: u16) {
            if let (Some(h), Some(con)) = (*self.hpc.lock().unwrap(), conpty()) {
                unsafe {
                    let _ = (con.resize)(h, Coord { x: cols.clamp(2, 1000) as i16, y: rows.clamp(2, 500) as i16 });
                }
            }
        }
        pub fn pid(&self) -> u32 {
            self.pid
        }
        /// 等进程结束（阻塞），返回退出码。之后关掉伪终端，读输出的一端随之读到结尾
        pub fn wait(&self) -> i32 {
            let p = self.process.clone();
            let mut code = 0u32;
            unsafe {
                WaitForSingleObject(p.0, INFINITE);
                let _ = GetExitCodeProcess(p.0, &mut code);
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
            self.close_pc();
            code as i32
        }
        fn close_pc(&self) {
            if let (Some(h), Some(con)) = (self.hpc.lock().unwrap().take(), conpty()) {
                // ClosePseudoConsole 在输出没被读走时可能卡住，放到单独的线程里做
                let h = h;
                std::thread::spawn(move || unsafe { (con.close)(h) });
            }
        }
    }

    impl Proc {
        /// 结束整个终端：shell 和它起的子进程（ping、python……）一起结束。可以重复调
        pub fn kill(&self) {
            unsafe {
                let _ = TerminateProcess(self.process.0, 1);
            }
            drop(self.job.lock().unwrap().take());
            self.close_pc();
        }
    }

    impl Drop for Proc {
        fn drop(&mut self) {
            self.kill();
        }
    }
}
