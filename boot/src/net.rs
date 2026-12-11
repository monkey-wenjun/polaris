//! Networking for the graphical boot menu.
//!
//! Uses the firmware's PXE Base Code protocol: one `dhcp()` call and then
//! TFTP downloads. That is the same stack the firmware already used to boot
//! this loader, so it needs no IP4/DHCP4 glue of our own.

use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use uefi::boot;
use uefi::prelude::*;
use uefi::proto::network::pxe::BaseCode;
use uefi::proto::network::IpAddress;
use uefi::CStr8;

/// Start the PXE base code and get a lease. Safe to call twice.
pub fn dhcp() -> Result<(), String> {
    let h = boot::get_handle_for_protocol::<BaseCode>()
        .map_err(|_| "no PXE base code protocol".to_string())?;
    let mut pxe = boot::open_protocol_exclusive::<BaseCode>(h)
        .map_err(|_| "cannot open PXE base code".to_string())?;
    // Already started by the firmware in the PXE boot path.
    let _ = pxe.start(false);
    pxe.dhcp(false)
        .map_err(|e| alloc::format!("dhcp failed: {e:?}"))
}

/// Read a whole file over TFTP.
pub fn tftp_get(server: [u8; 4], path: &str) -> Result<Vec<u8>, String> {
    let h = boot::get_handle_for_protocol::<BaseCode>()
        .map_err(|_| "no PXE base code protocol".to_string())?;
    let mut pxe = boot::open_protocol_exclusive::<BaseCode>(h)
        .map_err(|_| "cannot open PXE base code".to_string())?;
    let _ = pxe.start(false);

    let mut raw = Vec::with_capacity(path.len() + 1);
    raw.extend_from_slice(path.as_bytes());
    raw.push(0);
    let name = CStr8::from_bytes_with_nul(&raw)
        .map_err(|_| alloc::format!("bad TFTP path `{path}`"))?;
    let server = IpAddress::new_v4(server);

    let size = pxe
        .tftp_get_file_size(&server, name)
        .map_err(|e| alloc::format!("tftp size {path}: {e:?}"))?;
    if size == 0 {
        return Err(alloc::format!("{path} is empty"));
    }
    let mut buf = vec![0u8; size as usize];
    let read = pxe
        .tftp_read_file(&server, name, Some(&mut buf))
        .map_err(|e| alloc::format!("tftp read {path}: {e:?}"))?;
    buf.truncate(read as usize);
    Ok(buf)
}
