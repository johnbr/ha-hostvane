//! Linux capabilities: the agent may start with one (`i915::CAPABILITY`) and
//! never keeps it.

use std::io::{Error, Result};

#[repr(C)]
struct Header {
    version: u32,
    pid: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Data {
    effective: u32,
    permitted: u32,
    inheritable: u32,
}

/// _LINUX_CAPABILITY_VERSION_3: 64 bits, in two `Data`.
const V3: u32 = 0x2008_0522;

fn get() -> Result<[Data; 2]> {
    let mut h = Header { version: V3, pid: 0 };
    let mut d = [Data::default(); 2];
    // SAFETY: version 3 fills exactly two `Data`; pid 0 is this thread.
    if unsafe { libc::syscall(libc::SYS_capget, &mut h, d.as_mut_ptr()) } != 0 {
        return Err(Error::last_os_error());
    }
    Ok(d)
}

fn set(d: &[Data; 2]) -> Result<()> {
    let mut h = Header { version: V3, pid: 0 };
    // SAFETY: as in `get`, and the kernel only reads `d`.
    if unsafe { libc::syscall(libc::SYS_capset, &mut h, d.as_ptr()) } != 0 {
        return Err(Error::last_os_error());
    }
    Ok(())
}

/// Whether this thread holds, or could take up, any capability.
fn held() -> Result<bool> {
    Ok(get()?.iter().any(|x| x.effective | x.permitted | x.inheritable != 0))
}

/// Take up what this process was given. The binary's file capability is only
/// "permitted": marked "effective" as well, the kernel would refuse to run it
/// at all where the capability is out of bounds, as in some containers.
pub fn take_up() -> Result<()> {
    let mut d = get()?;
    if d.iter().all(|x| x.effective == x.permitted) {
        return Ok(());
    }
    d.iter_mut().for_each(|x| x.effective = x.permitted);
    set(&d)
}

/// Give up every capability for good. Capabilities are a thread's: call this
/// before starting others, which then have none either. Root is left alone.
pub fn drop_all() -> Result<()> {
    // SAFETY: geteuid can't fail.
    if unsafe { libc::geteuid() } == 0 || !held()? {
        return Ok(());
    }
    // Emptying the permitted set empties the ambient one with it.
    set(&[Data::default(); 2])?;
    if held()? { Err(Error::other("still held")) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    #[test]
    fn dropping_leaves_none() {
        // SAFETY: geteuid can't fail.
        let root = unsafe { libc::geteuid() } == 0;
        std::thread::spawn(move || {
            super::take_up().unwrap();
            super::drop_all().unwrap();
            assert!(root || !super::held().unwrap());
        })
        .join()
        .unwrap();
    }
}
