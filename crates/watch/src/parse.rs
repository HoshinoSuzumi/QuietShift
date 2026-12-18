use crate::Event;

/// Platform-neutral GUID representation for pure, zero-allocation event parsing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RawGuid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

impl RawGuid {
    pub const fn from_u128(v: u128) -> Self {
        Self {
            data1: (v >> 96) as u32,
            data2: (v >> 80) as u16,
            data3: (v >> 64) as u16,
            data4: (v as u64).to_be_bytes(),
        }
    }
}

/// `Microsoft-Windows-Kernel-Process` provider GUID:
/// `{22fb2cd6-0e7b-422b-a0c7-2fad1fd0e716}`.
pub(crate) const KERNEL_PROCESS_PROVIDER_GUID: RawGuid =
    RawGuid::from_u128(0x22fb2cd6_0e7b_422b_a0c7_2fad1fd0e716);

/// `EventTrace_LostEvent` (`RT_LOST_EVENT`) provider GUID:
/// `{6a399ae0-4bc6-4de9-870b-3657f8947e7e}`.
///
/// Emitted by Windows ETW in real-time sessions when events or buffers are dropped
/// before delivery to the consumer.
pub(crate) const RT_LOST_EVENT_GUID: RawGuid =
    RawGuid::from_u128(0x6a399ae0_4bc6_4de9_870b_3657f8947e7e);

/// `WINEVENT_KEYWORD_PROCESS` in `Microsoft-Windows-Kernel-Process`.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const WINEVENT_KEYWORD_PROCESS: u64 = 0x10;

/// Event ID 1 (`ProcessStart`) in `Microsoft-Windows-Kernel-Process`.
pub(crate) const EVENT_ID_PROCESS_START: u16 = 1;

/// Event ID 2 (`ProcessStop`) in `Microsoft-Windows-Kernel-Process`.
pub(crate) const EVENT_ID_PROCESS_STOP: u16 = 2;

/// Highest `ProcessStart` schema version verified against the Windows 11 manifest.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const MAX_KNOWN_START_VERSION: u8 = 5;

/// Highest `ProcessStop` schema version verified against the Windows 11 manifest.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const MAX_KNOWN_STOP_VERSION: u8 = 2;

#[inline]
fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let slice = bytes.get(offset..end)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// Parses only the numeric `ProcessID` (and `ParentProcessID` for start) from
/// a `Microsoft-Windows-Kernel-Process` event payload.
///
/// Never reads, copies, or retains image names, SIDs, package names, exit codes,
/// or any other trailing fields.
///
/// Verified against the Windows 11 `Microsoft-Windows-Kernel-Process` manifest:
/// - Event 1 (`ProcessStart`), versions 0..=2:
///   - `0..4`:   `ProcessID` (`u32`)
///   - `4..12`:  `CreateTime` (`FILETIME`)
///   - `12..16`: `ParentProcessID` (`u32`)
/// - Event 1 (`ProcessStart`), versions 3..=5 (and append-only successors):
///   - `0..4`:   `ProcessID` (`u32`)
///   - `4..12`:  `ProcessSequenceNumber` (`u64`)
///   - `12..20`: `CreateTime` (`FILETIME`)
///   - `20..24`: `ParentProcessID` (`u32`)
/// - Event 2 (`ProcessStop`), versions 0..=2 (and append-only successors):
///   - `0..4`:   `ProcessID` (`u32`)
pub(crate) fn parse_kernel_process_payload(
    event_id: u16,
    version: u8,
    user_data: &[u8],
) -> Option<Event> {
    match event_id {
        EVENT_ID_PROCESS_START => {
            let pid = read_u32_le(user_data, 0)?;
            let parent_offset = if version <= 2 { 12 } else { 20 };
            let parent = read_u32_le(user_data, parent_offset)?;
            Some(Event::Start { pid, parent })
        }
        EVENT_ID_PROCESS_STOP => {
            let pid = read_u32_le(user_data, 0)?;
            Some(Event::Exit { pid })
        }
        _ => None,
    }
}

/// Parses an ETW record header + raw payload into a public `Event`, if relevant.
pub(crate) fn parse_record(
    provider: RawGuid,
    event_id: u16,
    version: u8,
    user_data: &[u8],
) -> Option<Event> {
    if provider == RT_LOST_EVENT_GUID {
        return Some(Event::Lost);
    }
    if provider == KERNEL_PROCESS_PROVIDER_GUID {
        return parse_kernel_process_payload(event_id, version, user_data);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_start_v0_to_v2(pid: u32, parent: u32) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(&pid.to_le_bytes()); // ProcessID (0..4)
        buf.extend_from_slice(&0x01DB_0000_1234_5678u64.to_le_bytes()); // CreateTime (4..12)
        buf.extend_from_slice(&parent.to_le_bytes()); // ParentProcessID (12..16)
        buf.extend_from_slice(&1u32.to_le_bytes()); // SessionID
        buf.extend_from_slice(b"s\0e\0c\0r\0e\0t\0.\0e\0x\0e\0\0\0"); // trailing ImageName ignored
        buf
    }

    fn make_start_v3_to_v5(pid: u32, parent: u32) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(&pid.to_le_bytes()); // ProcessID (0..4)
        buf.extend_from_slice(&999u64.to_le_bytes()); // ProcessSequenceNumber (4..12)
        buf.extend_from_slice(&0x01DB_0000_1234_5678u64.to_le_bytes()); // CreateTime (12..20)
        buf.extend_from_slice(&parent.to_le_bytes()); // ParentProcessID (20..24)
        buf.extend_from_slice(&888u64.to_le_bytes()); // ParentProcessSequenceNumber
        buf.extend_from_slice(&1u32.to_le_bytes()); // SessionID
        buf.extend_from_slice(b"sensitive_payload_ignored");
        buf
    }

    #[test]
    fn parses_process_start_v0_v1_v2() {
        let payload = make_start_v0_to_v2(4242, 1024);
        for version in 0..=2 {
            assert_eq!(
                parse_record(KERNEL_PROCESS_PROVIDER_GUID, 1, version, &payload),
                Some(Event::Start {
                    pid: 4242,
                    parent: 1024
                })
            );
        }
    }

    #[test]
    fn parses_process_start_v3_v4_v5() {
        let payload = make_start_v3_to_v5(8888, 3333);
        for version in 3..=5 {
            assert_eq!(
                parse_record(KERNEL_PROCESS_PROVIDER_GUID, 1, version, &payload),
                Some(Event::Start {
                    pid: 8888,
                    parent: 3333
                })
            );
        }
    }

    #[test]
    fn parses_process_stop_all_versions() {
        let mut payload = Vec::new();
        payload.extend_from_slice(&7777u32.to_le_bytes());
        payload.extend_from_slice(&[0xAA; 64]); // CreateTime, ExitTime, ExitCode, ImageName...

        for version in 0..=2 {
            assert_eq!(
                parse_record(KERNEL_PROCESS_PROVIDER_GUID, 2, version, &payload),
                Some(Event::Exit { pid: 7777 })
            );
        }
    }

    #[test]
    fn parses_rt_lost_event() {
        assert_eq!(
            parse_record(RT_LOST_EVENT_GUID, 32, 0, &[]),
            Some(Event::Lost)
        );
    }

    #[test]
    fn ignores_non_start_stop_events_and_other_providers() {
        let payload = make_start_v3_to_v5(100, 1);
        // ProcessRundown (15), ThreadStart (3), ProcessInPrivateSet (27)
        assert_eq!(
            parse_record(KERNEL_PROCESS_PROVIDER_GUID, 15, 3, &payload),
            None
        );
        assert_eq!(
            parse_record(KERNEL_PROCESS_PROVIDER_GUID, 3, 1, &payload),
            None
        );
        assert_eq!(
            parse_record(KERNEL_PROCESS_PROVIDER_GUID, 27, 0, &payload),
            None
        );

        // Unrelated provider (e.g., EventTrace header GUID)
        let other = RawGuid::from_u128(0x68fdd900_4a3e_11d1_84f4_0000f80464e3);
        assert_eq!(parse_record(other, 1, 5, &payload), None);
    }

    #[test]
    fn handles_truncated_payloads_safely() {
        assert_eq!(
            parse_record(KERNEL_PROCESS_PROVIDER_GUID, 1, 2, &[0; 15]),
            None
        );
        assert_eq!(
            parse_record(KERNEL_PROCESS_PROVIDER_GUID, 1, 5, &[0; 23]),
            None
        );
        assert_eq!(
            parse_record(KERNEL_PROCESS_PROVIDER_GUID, 2, 2, &[0; 3]),
            None
        );
        assert_eq!(parse_record(KERNEL_PROCESS_PROVIDER_GUID, 2, 0, &[]), None);
    }
}
