//! Processes started from SplitView, for the Processes dialog and for routing
//! MCP requests to the SplitView the calling agent runs in.
//!
//! Which processes are ours, and which pane started them:
//! - Windows: SplitView puts itself in a named job at startup ([`track`]) and
//!   each pane's shell in a job of its own ([`adopt`]). Children inherit jobs,
//!   so membership survives what parent pids don't: msys `exec` replaces the
//!   process and leaves a dead parent pid, and orphans outlive their shell.
//! - Elsewhere: portable-pty makes each shell a session leader, so a process
//!   belongs to the pane whose shell's pid is its session id (orphans keep it
//!   unless they daemonize).

use std::collections::HashSet;

use sv_core::layout::PaneId;

#[derive(Debug, Clone)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    /// Session id (Unix); 0 on Windows.
    #[cfg_attr(windows, allow(dead_code))]
    pub sid: u32,
    pub name: String,
}

/// A shell SplitView spawned. Kept after its pane closes: its orphans still
/// trace back to it.
#[derive(Debug, Clone)]
pub struct Shell {
    pub pane: PaneId,
    pub pid: u32,
    /// The pane's job handle (Windows), as usize: HANDLE isn't Send.
    #[cfg_attr(not(windows), allow(dead_code))]
    job: usize,
}

/// Start tracking a pane's shell (and so everything it starts).
pub fn adopt(pane: PaneId, pid: u32) -> Shell {
    Shell {
        pane,
        pid,
        job: sys::pane_job(pid),
    }
}

/// One row of the Processes dialog.
#[derive(Debug, Clone)]
pub struct Row {
    pub pid: u32,
    pub name: String,
    /// The pane it runs under (live or closed); `None`: SplitView itself
    /// started it (git for the Explorer, …).
    pub pane: Option<PaneId>,
    /// Its pane is closed.
    pub orphan: bool,
    /// Shown when the row is expanded; empty / 0 / `None` when unknown.
    pub cmd: String,
    pub mem_kb: u64,
    pub up_secs: Option<u64>,
}

/// Command line, resident memory (KiB) and seconds running.
#[derive(Debug, Default)]
pub struct Details {
    pub cmd: String,
    pub mem_kb: u64,
    pub up_secs: Option<u64>,
}

/// `pid` and its ancestors, nearest first. Bounded: Windows reuses pids, so a
/// stale parent id can form a cycle.
#[cfg_attr(windows, allow(dead_code))]
pub fn ancestors(parents: &std::collections::HashMap<u32, u32>, pid: u32) -> Vec<u32> {
    let mut out = vec![pid];
    let mut cur = pid;
    while let Some(&p) = parents.get(&cur) {
        if p == 0 || out.contains(&p) || out.len() > 64 {
            break;
        }
        out.push(p);
        cur = p;
    }
    out
}

/// Every process started from this SplitView, orphans first. `live`: the
/// panes still open.
pub fn rows(shells: &[Shell], live: &HashSet<PaneId>) -> Vec<Row> {
    let table = snapshot();
    let me = std::process::id();
    let tracked = sys::tracked(&table, shells);
    let name_of = |pid: u32| table.iter().find(|p| p.pid == pid).map(|p| p.name.as_str());
    // An open pane's shell (Git Bash's launcher and the bash it starts).
    let is_shell = |p: &Proc| {
        shells.iter().any(|s| {
            live.contains(&s.pane)
                && (s.pid == p.pid || (s.pid == p.ppid && name_of(s.pid) == Some(&p.name)))
        })
    };
    let mut out: Vec<Row> = table
        .iter()
        .filter(|p| tracked.contains(&p.pid) && p.pid != me)
        // An open pane's shell is the pane itself; ConPTY's host is plumbing.
        .filter(|p| !is_shell(p))
        .filter(|p| !(p.ppid == me && is_console_host(&p.name)))
        .map(|p| {
            let pane = sys::pane_of(p, shells);
            Row {
                pid: p.pid,
                name: p.name.clone(),
                pane,
                orphan: pane.is_some_and(|id| !live.contains(&id)),
                cmd: String::new(),
                mem_kb: 0,
                up_secs: None,
            }
        })
        .collect();
    let pids: Vec<u32> = out.iter().map(|r| r.pid).collect();
    let mut details = sys::details(&pids);
    for r in &mut out {
        if let Some(d) = details.remove(&r.pid) {
            (r.cmd, r.mem_kb, r.up_secs) = (d.cmd, d.mem_kb, d.up_secs);
        }
    }
    out.sort_by_key(|r| (!r.orphan, r.pane.is_none(), r.pane, r.pid));
    out
}

fn is_console_host(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n == "conhost.exe" || n == "openconsole.exe"
}

/// Which of the running SplitViews (`instances`, pids, ours included) the
/// client on the loopback port `peer_port` runs under.
pub fn instance_of(peer_port: u16, instances: &[u32]) -> Option<u32> {
    sys::instance_of(sys::tcp_owner(peer_port)?, instances)
}

/// `ps` elapsed time, `[[dd-]hh:]mm:ss`, in seconds.
#[cfg_attr(windows, allow(dead_code))]
fn parse_etime(s: &str) -> Option<u64> {
    let (days, rest) = match s.split_once('-') {
        Some((d, r)) => (d.parse::<u64>().ok()?, r),
        None => (0, s),
    };
    let mut secs = 0;
    for part in rest.split(':') {
        secs = secs * 60 + part.parse::<u64>().ok()?;
    }
    Some(days * 86_400 + secs)
}

pub use sys::{kill, snapshot, track};

#[cfg(windows)]
mod sys {
    use std::collections::HashSet;
    use std::sync::OnceLock;

    use windows_sys::Wdk::System::Threading::{
        NtQueryInformationProcess, ProcessCommandLineInformation,
    };
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Foundation::{FILETIME, UNICODE_STRING};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_CONNECTIONS,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JobObjectBasicProcessIdList,
        OpenJobObjectW, QueryInformationJobObject,
    };
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SET_QUOTA, PROCESS_TERMINATE, TerminateProcess,
    };

    use super::{Details, Proc, Shell};
    use sv_core::layout::PaneId;

    /// This SplitView's job, as usize (HANDLE isn't Send). Never closed: it
    /// lives as long as the process.
    static JOB: OnceLock<usize> = OnceLock::new();
    /// Access right to query a job (winnt.h; not exported by windows-sys).
    const JOB_OBJECT_QUERY: u32 = 4;

    fn job_name(pid: u32) -> Vec<u16> {
        format!("Local\\SplitView-{pid}")
            .encode_utf16()
            .chain([0])
            .collect()
    }

    /// A job with default limits: nothing is killed when it closes, and no
    /// breakaway — msys (Cygwin) breaks every child away from a job that
    /// allows it, and then nothing under Git Bash would be tracked. Null on
    /// failure.
    fn new_job(name: Option<&[u16]>) -> HANDLE {
        // SAFETY: plain Win32 call.
        unsafe {
            CreateJobObjectW(
                std::ptr::null(),
                name.map_or(std::ptr::null(), |n| n.as_ptr()),
            )
        }
    }

    /// Put SplitView in a job named after its pid, so every descendant can be
    /// listed, and another SplitView can tell an agent runs under this one.
    pub fn track() {
        let job = new_job(Some(&job_name(std::process::id())));
        // SAFETY: plain Win32 calls on handles we own.
        unsafe {
            if job.is_null() {
                return;
            }
            if AssignProcessToJobObject(job, GetCurrentProcess()) == 0 {
                CloseHandle(job);
                return;
            }
        }
        let _ = JOB.set(job as usize);
    }

    /// A job of its own for a pane's shell (nested in ours). 0 on failure.
    /// shortcut: the shell runs a moment before it joins, so a child it
    /// starts in that moment stays out; upgrade by spawning it suspended.
    pub fn pane_job(pid: u32) -> usize {
        let job = new_job(None);
        // SAFETY: plain Win32 calls on handles we open (and close) here.
        unsafe {
            if job.is_null() {
                return 0;
            }
            let p = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
            let ok = !p.is_null() && AssignProcessToJobObject(job, p) != 0;
            if !p.is_null() {
                CloseHandle(p);
            }
            if !ok {
                CloseHandle(job);
                return 0;
            }
        }
        job as usize
    }

    fn open(pid: u32) -> HANDLE {
        // SAFETY: plain Win32 call; the caller closes the handle.
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) }
    }

    fn in_job(process: HANDLE, job: HANDLE) -> bool {
        let mut r = 0;
        // SAFETY: both handles are open for the duration of the call.
        unsafe { IsProcessInJob(process, job, &mut r) != 0 && r != 0 }
    }

    pub fn tracked(_table: &[Proc], _shells: &[Shell]) -> HashSet<u32> {
        let Some(&job) = JOB.get() else {
            return HashSet::new();
        };
        // Header (two u32) + ids; 4096 is plenty for one user's terminals.
        let mut buf = vec![0usize; 4098];
        // SAFETY: the buffer is as large as we say and outlives the call.
        let ok = unsafe {
            QueryInformationJobObject(
                job as HANDLE,
                JobObjectBasicProcessIdList,
                buf.as_mut_ptr().cast(),
                (buf.len() * size_of::<usize>()) as u32,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return HashSet::new();
        }
        // SAFETY: JOBOBJECT_BASIC_PROCESS_ID_LIST starts with two u32 counts.
        let n = unsafe { *(buf.as_ptr() as *const u32).add(1) } as usize;
        buf[1..1 + n.min(buf.len() - 1)]
            .iter()
            .map(|&p| p as u32)
            .collect()
    }

    pub fn pane_of(p: &Proc, shells: &[Shell]) -> Option<PaneId> {
        let h = open(p.pid);
        if h.is_null() {
            return None;
        }
        let pane = shells
            .iter()
            .find(|s| s.job != 0 && in_job(h, s.job as HANDLE))
            .map(|s| s.pane);
        // SAFETY: opened above.
        unsafe { CloseHandle(h) };
        pane
    }

    /// The innermost SplitView whose job holds `caller` (a SplitView started
    /// from another one's pane sits in both jobs).
    pub fn instance_of(caller: u32, instances: &[u32]) -> Option<u32> {
        let jobs: Vec<(u32, HANDLE)> = instances
            .iter()
            // SAFETY: plain Win32 call; closed below.
            .map(|&pid| {
                (pid, unsafe {
                    OpenJobObjectW(JOB_OBJECT_QUERY, 0, job_name(pid).as_ptr())
                })
            })
            .filter(|(_, j)| !j.is_null())
            .collect();
        let holds = |job: HANDLE, pid: u32| {
            let h = open(pid);
            let r = !h.is_null() && in_job(h, job);
            if !h.is_null() {
                // SAFETY: opened above.
                unsafe { CloseHandle(h) };
            }
            r
        };
        let found: Vec<&(u32, HANDLE)> = jobs.iter().filter(|(_, j)| holds(*j, caller)).collect();
        let inner = found
            .iter()
            .find(|(_, j)| !found.iter().any(|(other, oj)| oj != j && holds(*j, *other)))
            .map(|(pid, _)| *pid);
        for (_, j) in &jobs {
            // SAFETY: opened above.
            unsafe { CloseHandle(*j) };
        }
        inner
    }

    pub fn snapshot() -> Vec<Proc> {
        let mut out = Vec::new();
        // SAFETY: plain Win32 calls on a handle we open and close here.
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap == INVALID_HANDLE_VALUE {
                return out;
            }
            let mut e: PROCESSENTRY32W = std::mem::zeroed();
            e.dwSize = size_of::<PROCESSENTRY32W>() as u32;
            let mut ok = Process32FirstW(snap, &mut e);
            while ok != 0 {
                let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
                out.push(Proc {
                    pid: e.th32ProcessID,
                    ppid: e.th32ParentProcessID,
                    sid: 0,
                    name: String::from_utf16_lossy(&e.szExeFile[..len]),
                });
                ok = Process32NextW(snap, &mut e);
            }
            CloseHandle(snap);
        }
        out
    }

    /// The process that owns the loopback TCP endpoint `127.0.0.1:port`
    /// (the client side of a connection we accepted).
    pub fn tcp_owner(port: u16) -> Option<u32> {
        const AF_INET: u32 = 2;
        let mut size = 0u32;
        let mut buf: Vec<u32> = Vec::new();
        for _ in 0..4 {
            buf.resize(size as usize / 4 + 1, 0);
            // SAFETY: the buffer holds `size` bytes (u32-aligned for the rows).
            let r = unsafe {
                GetExtendedTcpTable(
                    buf.as_mut_ptr().cast(),
                    &mut size,
                    0,
                    AF_INET,
                    TCP_TABLE_OWNER_PID_CONNECTIONS,
                    0,
                )
            };
            if r == 0 {
                let n = buf[0] as usize;
                let row_words = size_of::<MIB_TCPROW_OWNER_PID>() / 4;
                let loopback = u32::from_ne_bytes([127, 0, 0, 1]);
                return buf[1..]
                    .chunks_exact(row_words)
                    .take(n)
                    .find(|w| w[1] == loopback && u16::from_be(w[2] as u16) == port)
                    .map(|w| w[5]);
            }
            // ERROR_INSUFFICIENT_BUFFER: `size` now says how much; try again.
        }
        None
    }

    pub fn details(pids: &[u32]) -> std::collections::HashMap<u32, Details> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        pids.iter()
            .filter_map(|&pid| {
                let h = open(pid);
                if h.is_null() {
                    return None;
                }
                let d = Details {
                    cmd: command_line(h),
                    mem_kb: memory_kb(h),
                    up_secs: started(h).map(|t| now.saturating_sub(t)),
                };
                // SAFETY: opened above.
                unsafe { CloseHandle(h) };
                Some((pid, d))
            })
            .collect()
    }

    /// The process's command line (Windows 8.1+; empty when denied).
    fn command_line(h: HANDLE) -> String {
        let mut len = 0u32;
        // SAFETY: a size query (null buffer, length 0), then a call with a
        // buffer of `len` bytes, u64-aligned for the UNICODE_STRING header.
        unsafe {
            NtQueryInformationProcess(
                h,
                ProcessCommandLineInformation,
                std::ptr::null_mut(),
                0,
                &mut len,
            );
            if len < size_of::<UNICODE_STRING>() as u32 || len > 1 << 20 {
                return String::new();
            }
            let mut buf = vec![0u64; len as usize / 8 + 1];
            if NtQueryInformationProcess(
                h,
                ProcessCommandLineInformation,
                buf.as_mut_ptr().cast(),
                len,
                &mut len,
            ) < 0
            {
                return String::new();
            }
            let us = &*(buf.as_ptr() as *const UNICODE_STRING);
            if us.Buffer.is_null() {
                return String::new();
            }
            // The text sits inside `buf`, right after the header.
            let text = std::slice::from_raw_parts(us.Buffer, us.Length as usize / 2);
            String::from_utf16_lossy(text)
        }
    }

    fn memory_kb(h: HANDLE) -> u64 {
        // SAFETY: the counters struct is as large as we say.
        unsafe {
            let mut m: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
            m.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
            if K32GetProcessMemoryInfo(h, &mut m, m.cb) == 0 {
                return 0;
            }
            m.WorkingSetSize as u64 / 1024
        }
    }

    /// Start time, in seconds since the Unix epoch.
    fn started(h: HANDLE) -> Option<u64> {
        let z = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut c, mut e, mut k, mut u) = (z, z, z, z);
        // SAFETY: four FILETIMEs we own.
        if unsafe { GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u) } == 0 {
            return None;
        }
        // FILETIME: 100 ns ticks since 1601.
        let t = (u64::from(c.dwHighDateTime) << 32) | u64::from(c.dwLowDateTime);
        Some(t / 10_000_000).and_then(|s| s.checked_sub(11_644_473_600))
    }

    pub fn kill(pid: u32) -> bool {
        // SAFETY: plain Win32 calls on a handle we open and close here.
        unsafe {
            let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
            if h.is_null() {
                return false;
            }
            let ok = TerminateProcess(h, 1) != 0;
            CloseHandle(h);
            ok
        }
    }
}

#[cfg(not(windows))]
mod sys {
    use std::collections::{HashMap, HashSet};
    use std::process::Command;

    use super::{Details, Proc, Shell, ancestors};
    use sv_core::layout::PaneId;

    pub fn track() {}

    pub fn pane_job(_pid: u32) -> usize {
        0
    }

    pub fn tracked(table: &[Proc], shells: &[Shell]) -> HashSet<u32> {
        table
            .iter()
            .filter(|p| shells.iter().any(|s| s.pid == p.sid))
            .map(|p| p.pid)
            .collect()
    }

    pub fn pane_of(p: &Proc, shells: &[Shell]) -> Option<PaneId> {
        shells.iter().find(|s| s.pid == p.sid).map(|s| s.pane)
    }

    /// The nearest SplitView above `caller` (Unix keeps parent chains intact
    /// until a parent dies).
    pub fn instance_of(caller: u32, instances: &[u32]) -> Option<u32> {
        let parents: HashMap<u32, u32> = snapshot().iter().map(|p| (p.pid, p.ppid)).collect();
        ancestors(&parents, caller)
            .into_iter()
            .find(|a| instances.contains(a))
    }

    pub fn snapshot() -> Vec<Proc> {
        let Ok(out) = Command::new("ps")
            .args(["-A", "-o", "pid=,ppid=,sess=,comm="])
            .output()
        else {
            return Vec::new();
        };
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| {
                let mut f = l.split_whitespace();
                let pid = f.next()?.parse().ok()?;
                let ppid = f.next()?.parse().ok()?;
                let sid = f.next()?.parse().unwrap_or(0);
                let name = f.collect::<Vec<_>>().join(" ");
                let name = name.rsplit('/').next().unwrap_or(&name).to_owned();
                Some(Proc {
                    pid,
                    ppid,
                    sid,
                    name,
                })
            })
            .collect()
    }

    pub fn details(pids: &[u32]) -> HashMap<u32, Details> {
        if pids.is_empty() {
            return HashMap::new();
        }
        let list: Vec<String> = pids.iter().map(u32::to_string).collect();
        let Ok(out) = Command::new("ps")
            .args(["-o", "pid=,rss=,etime=,args=", "-p", &list.join(",")])
            .output()
        else {
            return HashMap::new();
        };
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| {
                let mut f = l.split_whitespace();
                let pid = f.next()?.parse().ok()?;
                let mem_kb = f.next()?.parse().unwrap_or(0);
                let up_secs = super::parse_etime(f.next()?);
                let cmd = f.collect::<Vec<_>>().join(" ");
                Some((
                    pid,
                    Details {
                        cmd,
                        mem_kb,
                        up_secs,
                    },
                ))
            })
            .collect()
    }

    /// shortcut: asks `lsof`; without it MCP requests are served by the
    /// SplitView holding the port. Upgrade to /proc/net/tcp if that matters.
    pub fn tcp_owner(port: u16) -> Option<u32> {
        let out = Command::new("lsof")
            .args([
                "-nP",
                "-t",
                &format!("-iTCP@127.0.0.1:{port}"),
                "-sTCP:ESTABLISHED",
            ])
            .output()
            .ok()?;
        let me = std::process::id();
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| l.trim().parse().ok())
            .find(|&p| p != me)
    }

    pub fn kill(pid: u32) -> bool {
        Command::new("kill")
            .arg(pid.to_string())
            .status()
            .is_ok_and(|s| s.success())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ancestors_stop_at_cycles_and_roots() {
        let parents: std::collections::HashMap<u32, u32> =
            [(5, 4), (4, 3), (3, 0), (8, 9), (9, 8)].into();
        assert_eq!(ancestors(&parents, 5), vec![5, 4, 3]);
        assert_eq!(ancestors(&parents, 8), vec![8, 9]);
        assert_eq!(ancestors(&parents, 7), vec![7]);
    }

    #[test]
    fn etime_parses() {
        assert_eq!(parse_etime("05:07"), Some(307));
        assert_eq!(parse_etime("01:00:00"), Some(3600));
        assert_eq!(parse_etime("2-00:00:01"), Some(172_801));
        assert_eq!(parse_etime("x"), None);
    }

    #[test]
    fn details_of_this_process() {
        let me = std::process::id();
        let d = sys::details(&[me]);
        let d = &d[&me];
        assert!(
            !d.cmd.is_empty() && d.mem_kb > 0 && d.up_secs.is_some(),
            "{d:?}"
        );
    }

    #[test]
    fn finds_this_process_and_its_connection() {
        let me = std::process::id();
        assert!(snapshot().iter().any(|p| p.pid == me));
        let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let c = std::net::TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let port = c.local_addr().unwrap().port();
        // Unix skips our own pid (both ends are ours there).
        #[cfg(windows)]
        {
            assert_eq!(sys::tcp_owner(port), Some(me));
            // In our own named job, we're the instance that owns ourselves.
            track();
            assert_eq!(instance_of(port, &[me, 1]), Some(me));
        }
        let _ = port;
    }
}
