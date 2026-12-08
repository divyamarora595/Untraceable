//! Telemetry Lab: measures RSS/memory footprint, pipeline stage latency, and
//! verifies that zero non-loopback network sockets are opened by the process.

use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use thiserror::Error;

/// Memory footprint snapshot for the current process.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MemorySnapshot {
    pub pid: u32,
    pub working_set_bytes: u64,
    pub peak_working_set_bytes: u64,
    pub private_bytes: u64,
    pub working_set_mb: f64,
    pub timestamp_ms: u64,
}

/// Latency measurements (in milliseconds) for a single capture -> OCR -> LLM pass.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct StageTimings {
    pub capture_ms: u64,
    pub ocr_ms: u64,
    pub ttft_ms: Option<u64>,
    pub total_inference_ms: u64,
    pub total_pipeline_ms: u64,
}

/// Timer helper for measuring individual pipeline stages cleanly.
#[derive(Debug, Clone)]
pub struct StageTimer {
    started: Instant,
}

impl StageTimer {
    /// Starts a monotonic timer.
    pub fn start() -> Self {
        Self {
            started: Instant::now(),
        }
    }

    /// Returns elapsed milliseconds since `start()`.
    pub fn elapsed_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }
}

/// Transport protocol observed in the OS socket table.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum SocketProtocol {
    TcpV4,
    TcpV6,
    UdpV4,
    UdpV6,
}

/// A single socket owned by the target process.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SocketEntry {
    pub protocol: SocketProtocol,
    pub pid: u32,
    pub local_addr: IpAddr,
    pub local_port: u16,
    pub remote_addr: Option<IpAddr>,
    pub remote_port: Option<u16>,
    pub state: String,
    pub is_external: bool,
}

/// Result of auditing all active sockets owned by this process.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SocketAuditReport {
    pub pid: u32,
    pub total_sockets: usize,
    pub loopback_or_local_sockets: usize,
    pub external_sockets: Vec<SocketEntry>,
    pub passed: bool,
    pub timestamp_ms: u64,
}

/// Combined telemetry report surfaced to the UI and research logs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelemetryReport {
    pub memory: MemorySnapshot,
    pub socket_audit: SocketAuditReport,
    pub last_timings: StageTimings,
}

/// Errors returned by `telemetry_lab` checks.
#[derive(Debug, Error)]
pub enum TelemetryError {
    #[error("failed to query process memory counters: {0}")]
    MemoryQuery(String),
    #[error("failed to enumerate OS socket table: {0}")]
    SocketQuery(String),
    #[error("external (non-loopback) network socket detected: {0}")]
    ExternalSocketViolation(String),
}

/// Returns true if an IP address is strictly loopback or unspecified (local-only).
pub fn is_local_only_ip(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_unspecified(),
        IpAddr::V6(v6) => {
            if v6.is_loopback() || v6.is_unspecified() {
                return true;
            }
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return mapped.is_loopback() || mapped.is_unspecified();
            }
            false
        }
    }
}

/// Classifies whether a remote address/port represents an external network peer.
pub fn is_external_remote(remote_addr: Option<IpAddr>, remote_port: Option<u16>) -> bool {
    match (remote_addr, remote_port) {
        (Some(ip), Some(port)) if port != 0 => !is_local_only_ip(&ip),
        (Some(ip), None) => !is_local_only_ip(&ip),
        _ => false,
    }
}

/// Reads current process memory counters (RSS / Working Set and private bytes).
pub fn sample_memory() -> Result<MemorySnapshot, TelemetryError> {
    let pid = std::process::id();
    let timestamp_ms = now_unix_ms();

    #[cfg(target_os = "windows")]
    {
        use windows::Win32::System::ProcessStatus::{
            GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
        };
        use windows::Win32::System::Threading::GetCurrentProcess;

        let mut pmc = PROCESS_MEMORY_COUNTERS {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            ..Default::default()
        };

        unsafe {
            let handle = GetCurrentProcess();
            GetProcessMemoryInfo(handle, &mut pmc, pmc.cb)
                .map_err(|e| TelemetryError::MemoryQuery(e.to_string()))?;
        }

        let working_set = pmc.WorkingSetSize as u64;
        return Ok(MemorySnapshot {
            pid,
            working_set_bytes: working_set,
            peak_working_set_bytes: pmc.PeakWorkingSetSize as u64,
            private_bytes: pmc.PagefileUsage as u64,
            working_set_mb: (working_set as f64) / (1024.0 * 1024.0),
            timestamp_ms,
        });
    }

    #[cfg(not(target_os = "windows"))]
    {
        Ok(MemorySnapshot {
            pid,
            working_set_bytes: 0,
            peak_working_set_bytes: 0,
            private_bytes: 0,
            working_set_mb: 0.0,
            timestamp_ms,
        })
    }
}

/// Enumerates active TCP/UDP sockets owned by the current process and checks for external peers.
pub fn audit_process_sockets() -> Result<SocketAuditReport, TelemetryError> {
    let pid = std::process::id();
    let entries = enumerate_pid_sockets(pid)?;
    let external_sockets: Vec<SocketEntry> =
        entries.iter().filter(|e| e.is_external).cloned().collect();
    let total_sockets = entries.len();
    let loopback_or_local_sockets = total_sockets.saturating_sub(external_sockets.len());

    Ok(SocketAuditReport {
        pid,
        total_sockets,
        loopback_or_local_sockets,
        passed: external_sockets.is_empty(),
        external_sockets,
        timestamp_ms: now_unix_ms(),
    })
}

/// Asserts that the current process has zero active non-loopback network sockets.
pub fn assert_zero_external_sockets() -> Result<SocketAuditReport, TelemetryError> {
    let report = audit_process_sockets()?;
    if !report.passed {
        let summary = report
            .external_sockets
            .iter()
            .map(|s| {
                format!(
                    "{:?} {:?}:{:?}",
                    s.protocol, s.remote_addr, s.remote_port
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        return Err(TelemetryError::ExternalSocketViolation(summary));
    }
    Ok(report)
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(target_os = "windows")]
fn enumerate_pid_sockets(target_pid: u32) -> Result<Vec<SocketEntry>, TelemetryError> {
    use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR};
    use windows::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, GetExtendedUdpTable, MIB_TCP6ROW_OWNER_PID,
        MIB_TCP6TABLE_OWNER_PID, MIB_TCPROW_OWNER_PID, MIB_TCPTABLE_OWNER_PID,
        MIB_UDP6ROW_OWNER_PID, MIB_UDP6TABLE_OWNER_PID, MIB_UDPROW_OWNER_PID,
        MIB_UDPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_ALL, UDP_TABLE_OWNER_PID,
    };
    use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6};

    let mut out = Vec::new();

    // Helper for querying TCP tables (IPv4 & IPv6)
    unsafe fn query_tcp_table(af: u16) -> Result<Vec<u8>, TelemetryError> {
        let mut size = 0u32;
        let res = GetExtendedTcpTable(
            None,
            &mut size,
            false,
            af as u32,
            TCP_TABLE_OWNER_PID_ALL,
            0,
        );
        if res != ERROR_INSUFFICIENT_BUFFER.0 && res != NO_ERROR.0 {
            return Err(TelemetryError::SocketQuery(format!(
                "GetExtendedTcpTable size query failed: {res}"
            )));
        }
        if size == 0 {
            return Ok(Vec::new());
        }
        let mut buf = vec![0u8; size as usize];
        let res = GetExtendedTcpTable(
            Some(buf.as_mut_ptr() as *mut core::ffi::c_void),
            &mut size,
            false,
            af as u32,
            TCP_TABLE_OWNER_PID_ALL,
            0,
        );
        if res != NO_ERROR.0 {
            return Err(TelemetryError::SocketQuery(format!(
                "GetExtendedTcpTable read failed: {res}"
            )));
        }
        Ok(buf)
    }

    // Helper for querying UDP tables (IPv4 & IPv6)
    unsafe fn query_udp_table(af: u16) -> Result<Vec<u8>, TelemetryError> {
        let mut size = 0u32;
        let res = GetExtendedUdpTable(
            None,
            &mut size,
            false,
            af as u32,
            UDP_TABLE_OWNER_PID,
            0,
        );
        if res != ERROR_INSUFFICIENT_BUFFER.0 && res != NO_ERROR.0 {
            return Err(TelemetryError::SocketQuery(format!(
                "GetExtendedUdpTable size query failed: {res}"
            )));
        }
        if size == 0 {
            return Ok(Vec::new());
        }
        let mut buf = vec![0u8; size as usize];
        let res = GetExtendedUdpTable(
            Some(buf.as_mut_ptr() as *mut core::ffi::c_void),
            &mut size,
            false,
            af as u32,
            UDP_TABLE_OWNER_PID,
            0,
        );
        if res != NO_ERROR.0 {
            return Err(TelemetryError::SocketQuery(format!(
                "GetExtendedUdpTable read failed: {res}"
            )));
        }
        Ok(buf)
    }

    // 1. IPv4 TCP
    let tcp4_buf = unsafe { query_tcp_table(AF_INET.0)? };
    if tcp4_buf.len() >= std::mem::size_of::<u32>() {
        unsafe {
            let table = &*(tcp4_buf.as_ptr() as *const MIB_TCPTABLE_OWNER_PID);
            let count = table.dwNumEntries as usize;
            let rows_ptr = core::ptr::addr_of!(table.table) as *const MIB_TCPROW_OWNER_PID;
            let rows = core::slice::from_raw_parts(rows_ptr, count);
            for row in rows {
                if row.dwOwningPid != target_pid {
                    continue;
                }
                let local_addr = IpAddr::V4(Ipv4Addr::from(u32::from_be(row.dwLocalAddr)));
                let remote_addr = IpAddr::V4(Ipv4Addr::from(u32::from_be(row.dwRemoteAddr)));
                let local_port = u16::from_be(row.dwLocalPort as u16);
                let remote_port = u16::from_be(row.dwRemotePort as u16);
                let is_listening = row.dwState == 2; // MIB_TCP_STATE_LISTEN
                let external = !is_listening && is_external_remote(Some(remote_addr), Some(remote_port));

                out.push(SocketEntry {
                    protocol: SocketProtocol::TcpV4,
                    pid: row.dwOwningPid,
                    local_addr,
                    local_port,
                    remote_addr: Some(remote_addr),
                    remote_port: Some(remote_port),
                    state: tcp_state_label(row.dwState).to_string(),
                    is_external: external,
                });
            }
        }
    }

    // 2. IPv6 TCP
    let tcp6_buf = unsafe { query_tcp_table(AF_INET6.0)? };
    if tcp6_buf.len() >= std::mem::size_of::<u32>() {
        unsafe {
            let table = &*(tcp6_buf.as_ptr() as *const MIB_TCP6TABLE_OWNER_PID);
            let count = table.dwNumEntries as usize;
            let rows_ptr = core::ptr::addr_of!(table.table) as *const MIB_TCP6ROW_OWNER_PID;
            let rows = core::slice::from_raw_parts(rows_ptr, count);
            for row in rows {
                if row.dwOwningPid != target_pid {
                    continue;
                }
                let local_addr = IpAddr::V6(Ipv6Addr::from(row.ucLocalAddr));
                let remote_addr = IpAddr::V6(Ipv6Addr::from(row.ucRemoteAddr));
                let local_port = u16::from_be(row.dwLocalPort as u16);
                let remote_port = u16::from_be(row.dwRemotePort as u16);
                let is_listening = row.dwState == 2;
                let external = !is_listening && is_external_remote(Some(remote_addr), Some(remote_port));

                out.push(SocketEntry {
                    protocol: SocketProtocol::TcpV6,
                    pid: row.dwOwningPid,
                    local_addr,
                    local_port,
                    remote_addr: Some(remote_addr),
                    remote_port: Some(remote_port),
                    state: tcp_state_label(row.dwState).to_string(),
                    is_external: external,
                });
            }
        }
    }

    // 3. IPv4 UDP
    let udp4_buf = unsafe { query_udp_table(AF_INET.0)? };
    if udp4_buf.len() >= std::mem::size_of::<u32>() {
        unsafe {
            let table = &*(udp4_buf.as_ptr() as *const MIB_UDPTABLE_OWNER_PID);
            let count = table.dwNumEntries as usize;
            let rows_ptr = core::ptr::addr_of!(table.table) as *const MIB_UDPROW_OWNER_PID;
            let rows = core::slice::from_raw_parts(rows_ptr, count);
            for row in rows {
                if row.dwOwningPid != target_pid {
                    continue;
                }
                let local_addr = IpAddr::V4(Ipv4Addr::from(u32::from_be(row.dwLocalAddr)));
                let local_port = u16::from_be(row.dwLocalPort as u16);
                let external = !is_local_only_ip(&local_addr);
                out.push(SocketEntry {
                    protocol: SocketProtocol::UdpV4,
                    pid: row.dwOwningPid,
                    local_addr,
                    local_port,
                    remote_addr: None,
                    remote_port: None,
                    state: "BOUND".to_string(),
                    is_external: external,
                });
            }
        }
    }

    // 4. IPv6 UDP
    let udp6_buf = unsafe { query_udp_table(AF_INET6.0)? };
    if udp6_buf.len() >= std::mem::size_of::<u32>() {
        unsafe {
            let table = &*(udp6_buf.as_ptr() as *const MIB_UDP6TABLE_OWNER_PID);
            let count = table.dwNumEntries as usize;
            let rows_ptr = core::ptr::addr_of!(table.table) as *const MIB_UDP6ROW_OWNER_PID;
            let rows = core::slice::from_raw_parts(rows_ptr, count);
            for row in rows {
                if row.dwOwningPid != target_pid {
                    continue;
                }
                let local_addr = IpAddr::V6(Ipv6Addr::from(row.ucLocalAddr));
                let local_port = u16::from_be(row.dwLocalPort as u16);
                let external = !is_local_only_ip(&local_addr);
                out.push(SocketEntry {
                    protocol: SocketProtocol::UdpV6,
                    pid: row.dwOwningPid,
                    local_addr,
                    local_port,
                    remote_addr: None,
                    remote_port: None,
                    state: "BOUND".to_string(),
                    is_external: external,
                });
            }
        }
    }

    Ok(out)
}

#[cfg(target_os = "windows")]
fn tcp_state_label(state: u32) -> &'static str {
    match state {
        1 => "CLOSED",
        2 => "LISTEN",
        3 => "SYN_SENT",
        4 => "SYN_RCVD",
        5 => "ESTABLISHED",
        6 => "FIN_WAIT1",
        7 => "FIN_WAIT2",
        8 => "CLOSE_WAIT",
        9 => "CLOSING",
        10 => "LAST_ACK",
        11 => "TIME_WAIT",
        12 => "DELETE_TCB",
        _ => "UNKNOWN",
    }
}

#[cfg(not(target_os = "windows"))]
fn enumerate_pid_sockets(_target_pid: u32) -> Result<Vec<SocketEntry>, TelemetryError> {
    Ok(Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_loopback_and_unspecified_as_local() {
        assert!(is_local_only_ip(&IpAddr::V4(Ipv4Addr::LOCALHOST)));
        assert!(is_local_only_ip(&IpAddr::V4(Ipv4Addr::new(127, 0, 1, 9))));
        assert!(is_local_only_ip(&IpAddr::V4(Ipv4Addr::UNSPECIFIED)));
        assert!(is_local_only_ip(&IpAddr::V6(Ipv6Addr::LOCALHOST)));
        assert!(is_local_only_ip(&IpAddr::V6(Ipv6Addr::UNSPECIFIED)));
        assert!(is_local_only_ip(&IpAddr::V6(
            "::ffff:127.0.0.1".parse().unwrap()
        )));
    }

    #[test]
    fn classifies_public_and_lan_ips_as_external() {
        let public_v4: IpAddr = "1.1.1.1".parse().unwrap();
        let lan_v4: IpAddr = "192.168.1.50".parse().unwrap();
        let public_v6: IpAddr = "2606:4700:4700::1111".parse().unwrap();

        assert!(!is_local_only_ip(&public_v4));
        assert!(!is_local_only_ip(&lan_v4));
        assert!(!is_local_only_ip(&public_v6));

        assert!(is_external_remote(Some(public_v4), Some(443)));
        assert!(!is_external_remote(Some(public_v4), Some(0)));
        assert!(!is_external_remote(
            Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            Some(11434)
        ));
    }

    #[test]
    fn memory_and_socket_audit_run_cleanly() {
        let mem = sample_memory().expect("sample_memory should succeed");
        assert_eq!(mem.pid, std::process::id());
        #[cfg(target_os = "windows")]
        assert!(mem.working_set_bytes > 0);

        let audit = assert_zero_external_sockets().expect("test process has no external sockets");
        assert!(audit.passed);
    }
}
