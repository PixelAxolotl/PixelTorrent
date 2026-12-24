#[cfg(test)]
pub(crate) mod tests;

use crate::Error;
use std::{ffi::CString, num::NonZeroU32, str::FromStr};

#[derive(Debug, Clone)]
pub struct BindDevice {
    #[allow(unused)]
    index: NonZeroU32,
    #[allow(unused)]
    name: CString,
}

impl BindDevice {
    #[cfg(not(windows))]
    pub fn new_from_name(name: &str) -> crate::Result<Self> {
        let name = CString::new(name).map_err(|_| Error::BindDeviceInvalid)?;

        let index = unsafe { libc::if_nametoindex(name.as_ptr()) };
        let index = NonZeroU32::new(index)
            .ok_or_else(|| Error::BindDeviceInvalidError(std::io::Error::last_os_error()))?;
        Ok(Self { index, name })
    }

    /// Windows: resolve an adapter by its friendly name (e.g. "Ethernet",
    /// "ProtonVPN") or its AdapterName GUID string, case-insensitively.
    #[cfg(windows)]
    pub fn new_from_name(name: &str) -> crate::Result<Self> {
        let cname = CString::new(name).map_err(|_| Error::BindDeviceInvalid)?;
        let index = windows_impl::adapter_index(name)
            .and_then(NonZeroU32::new)
            .ok_or_else(|| {
                Error::BindDeviceInvalidError(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("network adapter {name:?} not found"),
                ))
            })?;
        Ok(Self { index, name: cname })
    }

    pub fn index(&self) -> NonZeroU32 {
        self.index
    }

    pub fn name(&self) -> &str {
        // We constructed from a string so this can't fail
        unsafe { std::str::from_utf8_unchecked(self.name.to_bytes()) }
    }

    #[cfg(target_os = "macos")]
    pub fn bind_sref(&self, sref: &socket2::Socket, is_v6: bool) -> crate::Result<()> {
        if is_v6 {
            sref.bind_device_by_index_v6(Some(self.index))
                .map_err(Error::BindDeviceSetDeviceError)
        } else {
            sref.bind_device_by_index_v4(Some(self.index))
                .map_err(Error::BindDeviceSetDeviceError)
        }
    }

    #[cfg(not(any(target_os = "macos", windows)))]
    pub fn bind_sref(&self, sref: &socket2::Socket, _is_v6: bool) -> crate::Result<()> {
        let name = self.name.as_bytes_with_nul();
        sref.bind_device(Some(name))
            .map_err(Error::BindDeviceSetDeviceError)
    }

    /// Windows: steers outgoing traffic (TCP connect, UDP send) out of the
    /// adapter via IP_UNICAST_IF / IPV6_UNICAST_IF. It fails closed: if the
    /// adapter is down the send/connect errors instead of using another route.
    #[cfg(windows)]
    pub fn bind_sref(&self, sref: &socket2::Socket, is_v6: bool) -> crate::Result<()> {
        windows_impl::bind(sref, self.index.get(), is_v6).map_err(Error::BindDeviceSetDeviceError)
    }
}

#[cfg(windows)]
mod windows_impl {
    use std::io;
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Foundation::ERROR_BUFFER_OVERFLOW;
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
        GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::Networking::WinSock::{
        AF_UNSPEC, IP_UNICAST_IF, IPPROTO_IP, IPPROTO_IPV6, IPV6_UNICAST_IF, IPV6_V6ONLY, SOCKET,
        SOCKET_ERROR, getsockopt, setsockopt,
    };

    pub(super) fn adapter_index(wanted: &str) -> Option<u32> {
        let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
        let mut size: u32 = 16 * 1024;
        // u64 backing for 8-byte alignment.
        let mut buf: Vec<u64> = Vec::new();
        for _ in 0..8 {
            buf.resize((size as usize).div_ceil(8), 0);
            let head = buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH;
            let rc = unsafe {
                GetAdaptersAddresses(AF_UNSPEC as u32, flags, std::ptr::null(), head, &mut size)
            };
            if rc == ERROR_BUFFER_OVERFLOW {
                continue;
            }
            if rc != 0 {
                return None;
            }
            let mut cur = head as *const IP_ADAPTER_ADDRESSES_LH;
            while !cur.is_null() {
                let a = unsafe { &*cur };
                let guid = unsafe { cstr_to_string(a.AdapterName) };
                let friendly = unsafe { wide_to_string(a.FriendlyName) };
                if guid.eq_ignore_ascii_case(wanted)
                    || friendly.to_lowercase() == wanted.to_lowercase()
                {
                    let idx = unsafe { a.Anonymous1.Anonymous.IfIndex };
                    return Some(if idx != 0 { idx } else { a.Ipv6IfIndex });
                }
                cur = a.Next;
            }
            return None;
        }
        None
    }

    unsafe fn cstr_to_string(p: *const u8) -> String {
        if p.is_null() {
            return String::new();
        }
        let mut n = 0;
        while unsafe { *p.add(n) } != 0 {
            n += 1;
        }
        String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(p, n) }).into_owned()
    }

    unsafe fn wide_to_string(p: *const u16) -> String {
        if p.is_null() {
            return String::new();
        }
        let mut n = 0;
        while unsafe { *p.add(n) } != 0 {
            n += 1;
        }
        String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, n) })
    }

    fn set_u32(s: SOCKET, level: i32, opt: i32, val: u32) -> io::Result<()> {
        let rc = unsafe {
            setsockopt(
                s,
                level,
                opt,
                &val as *const u32 as *const u8,
                size_of::<u32>() as i32,
            )
        };
        if rc == SOCKET_ERROR {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn is_only_v6(s: SOCKET) -> io::Result<bool> {
        let mut val: u32 = 0;
        let mut len = size_of::<u32>() as i32;
        let rc = unsafe {
            getsockopt(
                s,
                IPPROTO_IPV6,
                IPV6_V6ONLY,
                &mut val as *mut u32 as *mut u8,
                &mut len,
            )
        };
        if rc == SOCKET_ERROR {
            Err(io::Error::last_os_error())
        } else {
            Ok(val != 0)
        }
    }

    pub(super) fn bind(sock: &socket2::Socket, index: u32, is_v6: bool) -> io::Result<()> {
        let s = sock.as_raw_socket() as SOCKET;
        // IP_UNICAST_IF takes the index in network byte order,
        // IPV6_UNICAST_IF in host byte order.
        let v4 = set_u32(s, IPPROTO_IP, IP_UNICAST_IF, index.to_be());
        if !is_v6 {
            return v4;
        }
        // A v6 socket that can't be pinned (e.g. the adapter has no IPv6) must
        // not be used: it could send out of another adapter, so fail this one
        // socket. Sockets that have to work without IPv6 are created as v4.
        set_u32(s, IPPROTO_IPV6, IPV6_UNICAST_IF, index)
            .map_err(|e| io::Error::new(e.kind(), format!("can't pin IPv6 to the adapter: {e}")))?;
        // A dual-stack v6 socket also sends v4 traffic, so it needs both.
        if let Err(e) = v4 {
            if !is_only_v6(s)? {
                return Err(e);
            }
        }
        Ok(())
    }
}

impl FromStr for BindDevice {
    type Err = crate::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new_from_name(s)
    }
}
