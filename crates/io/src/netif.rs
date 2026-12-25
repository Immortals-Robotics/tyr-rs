//! The machine's network interfaces, which `std` cannot list. Joining a multicast group on
//! every network needs them.
#![allow(unsafe_code)]

use std::net::Ipv4Addr;

use crate::net::Error;

/// One IPv4 address of one interface. An interface with two addresses is listed twice, and one
/// without an IPv4 address is not listed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Interface {
    /// `eth0` or `en0`; on Windows the name in the network settings, such as `Ethernet 2`.
    pub name: String,
    /// The OS's number for the interface.
    pub index: u32,
    pub addr: Ipv4Addr,
    /// Switched on. Programs on this machine reach each other through it, cable or not.
    pub up: bool,
    /// Has a working link. Windows does not tell the two apart: there it is the same as `up`.
    pub carrier: bool,
    pub loopback: bool,
    /// What the OS claims. Linux does not set it for loopback, where multicast works anyway.
    pub multicast: bool,
}

/// Lists the interfaces in the OS's order.
#[cfg(unix)]
pub fn interfaces() -> Result<Vec<Interface>, Error> {
    use std::ffi::CStr;

    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `head` is a valid place for the list pointer.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return Err(Error::Os("list network interfaces", std::io::Error::last_os_error()));
    }
    let mut found = Vec::new();
    let mut next = head;
    // SAFETY: `next` is null or a node of the list, which lives until `freeifaddrs` below.
    while let Some(node) = unsafe { next.as_ref() } {
        next = node.ifa_next;
        // SAFETY: the address is null or points to a socket address, whose family is always set.
        let family = unsafe { node.ifa_addr.as_ref() }.map(|addr| i32::from(addr.sa_family));
        if family != Some(libc::AF_INET) {
            continue;
        }
        // SAFETY: an `AF_INET` address is a `sockaddr_in`. The unaligned read asks nothing of the
        // alignment the OS chose.
        let addr = unsafe { node.ifa_addr.cast::<libc::sockaddr_in>().read_unaligned() };
        // SAFETY: the name is a C string that lives as long as the list.
        let name = unsafe { CStr::from_ptr(node.ifa_name) };
        // SAFETY: as above; the function only reads the name.
        let index = unsafe { libc::if_nametoindex(name.as_ptr()) };
        if index == 0 {
            continue; // Unplugged since the list was made.
        }
        let has = |flag: libc::c_int| node.ifa_flags & flag as libc::c_uint != 0;
        found.push(Interface {
            name: name.to_string_lossy().into_owned(),
            index,
            addr: Ipv4Addr::from(u32::from_be(addr.sin_addr.s_addr)),
            up: has(libc::IFF_UP),
            carrier: has(libc::IFF_RUNNING),
            loopback: has(libc::IFF_LOOPBACK),
            multicast: has(libc::IFF_MULTICAST),
        });
    }
    // SAFETY: `head` came from `getifaddrs`, is freed once, and nothing in `found` points into it.
    unsafe { libc::freeifaddrs(head) };
    Ok(found)
}

/// Lists the interfaces in the OS's order.
#[cfg(windows)]
pub fn interfaces() -> Result<Vec<Interface>, Error> {
    use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_NO_DATA, ERROR_SUCCESS};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses,
        IF_TYPE_SOFTWARE_LOOPBACK, IP_ADAPTER_ADDRESSES_LH, IP_ADAPTER_NO_MULTICAST,
    };
    use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

    // `u64` gives the buffer the alignment of the structs in it. 16 KiB is what Microsoft advises
    // to start with; the loop covers a machine that needs more, or an adapter added in between.
    let mut buf = vec![0u64; 2048];
    let mut status = ERROR_BUFFER_OVERFLOW;
    for _ in 0..4 {
        let mut bytes = (buf.len() * 8) as u32;
        // SAFETY: `buf` is writable for `bytes` bytes and aligned for the struct.
        status = unsafe {
            GetAdaptersAddresses(
                u32::from(AF_INET),
                GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER,
                std::ptr::null(),
                buf.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if status != ERROR_BUFFER_OVERFLOW {
            break;
        }
        buf.resize(bytes as usize / 8 + 1, 0);
    }
    match status {
        ERROR_SUCCESS => {}
        ERROR_NO_DATA => return Ok(Vec::new()),
        code => {
            let error = std::io::Error::from_raw_os_error(code as i32);
            return Err(Error::Os("list network interfaces", error));
        }
    }

    let mut found = Vec::new();
    let mut next: *const IP_ADAPTER_ADDRESSES_LH = buf.as_ptr().cast();
    // SAFETY: the call succeeded, so `next` is null or an adapter inside `buf`, which outlives it.
    while let Some(adapter) = unsafe { next.as_ref() } {
        next = adapter.Next;
        let mut name_len = 0;
        // SAFETY: the name is a zero-terminated UTF-16 string inside `buf`.
        while unsafe { *adapter.FriendlyName.add(name_len) } != 0 {
            name_len += 1;
        }
        // SAFETY: the loop above found `name_len` units before the terminator.
        let name = unsafe { std::slice::from_raw_parts(adapter.FriendlyName, name_len) };
        // SAFETY: both forms of the union are plain integers, always initialised.
        let index = unsafe { adapter.Anonymous1.Anonymous.IfIndex };
        // SAFETY: as above.
        let flags = unsafe { adapter.Anonymous2.Flags };

        let mut unicast = adapter.FirstUnicastAddress;
        // SAFETY: null or an address entry inside `buf`.
        while let Some(entry) = unsafe { unicast.as_ref() } {
            unicast = entry.Next;
            // SAFETY: every socket address starts with its family.
            let family = unsafe { entry.Address.lpSockaddr.cast::<u16>().read_unaligned() };
            if family != AF_INET || (entry.Address.iSockaddrLength as usize) < size_of::<SOCKADDR_IN>() {
                continue;
            }
            // SAFETY: an IPv4 address of full length is a `SOCKADDR_IN`.
            let addr = unsafe { entry.Address.lpSockaddr.cast::<SOCKADDR_IN>().read_unaligned() };
            // SAFETY: every form of the union is the same four bytes.
            let addr = unsafe { addr.sin_addr.S_un.S_addr };
            found.push(Interface {
                name: String::from_utf16_lossy(name),
                index,
                addr: Ipv4Addr::from(u32::from_be(addr)),
                up: adapter.OperStatus == IfOperStatusUp,
                carrier: adapter.OperStatus == IfOperStatusUp,
                loopback: adapter.IfType == IF_TYPE_SOFTWARE_LOOPBACK,
                multicast: flags & IP_ADAPTER_NO_MULTICAST == 0,
            });
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_is_listed() {
        let found = interfaces().unwrap();
        let lo = found.iter().find(|i| i.addr == Ipv4Addr::LOCALHOST).unwrap();
        assert!(lo.loopback && lo.up && lo.carrier, "{lo:?}");
        assert!(lo.index > 0 && !lo.name.is_empty(), "{lo:?}");
        // Loopback can have other addresses too, as in some containers.
        assert!(found.iter().all(|i| i.loopback || !i.addr.is_loopback()), "{found:?}");
    }
}
