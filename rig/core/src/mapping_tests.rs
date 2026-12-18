use super::*;
use std::os::fd::AsFd;

/// A memfd of `len` bytes: shared memory standing in for a dumb buffer (no DRM card here).
fn memfd(len: usize) -> std::fs::File {
    use std::os::fd::FromRawFd;
    let fd = unsafe { libc::memfd_create(c"mapping-test".as_ptr(), libc::MFD_CLOEXEC) };
    assert!(fd >= 0, "{}", std::io::Error::last_os_error());
    let f = unsafe { std::fs::File::from_raw_fd(fd) };
    f.set_len(len as u64).unwrap();
    f
}

/// Whether `addr` is mapped from the file of inode `ino` (another test thread may map something
/// else at the same address once it is unmapped: the address alone would flake).
fn mapped(addr: usize, ino: u64) -> bool {
    std::fs::read_to_string("/proc/self/maps")
        .unwrap()
        .lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            let (a, b) = f.next()?.split_once('-')?;
            let inode = f.nth(3)?.parse::<u64>().ok()?;
            Some((a, b, inode))
        })
        .any(|(a, b, inode)| {
            let (a, b) = (
                usize::from_str_radix(a, 16).unwrap(),
                usize::from_str_radix(b, 16).unwrap(),
            );
            inode == ino && (a..b).contains(&addr)
        })
}

/// vstack#51: the mapping is the file's memory, both ways, at the offset asked for.
#[test]
fn a_mapping_is_the_files_memory_at_its_offset() {
    use std::os::unix::fs::FileExt;
    let f = memfd(3 * 4096);
    let mut m = unsafe { Mapping::new(f.as_fd(), 4096, 2 * 4096) }.unwrap();
    assert_eq!(m.bytes().len(), 2 * 4096);
    m.bytes()[0] = 0xAB;
    m.bytes()[2 * 4096 - 1] = 0xCD;
    let mut b = [0u8; 1];
    f.read_exact_at(&mut b, 4096).unwrap();
    assert_eq!(b, [0xAB]);
    f.read_exact_at(&mut b, 3 * 4096 - 1).unwrap();
    assert_eq!(b, [0xCD]);
    f.write_all_at(&[0x11], 4097).unwrap();
    assert_eq!(m.bytes()[1], 0x11);
}

#[test]
fn a_mapping_is_unmapped_when_dropped() {
    let f = memfd(4096);
    let mut m = unsafe { Mapping::new(f.as_fd(), 0, 4096) }.unwrap();
    let addr = m.bytes().as_ptr() as usize;
    let ino = std::os::unix::fs::MetadataExt::ino(&f.metadata().unwrap());
    assert!(mapped(addr, ino));
    drop(m);
    assert!(!mapped(addr, ino), "unmapped on drop");
}

#[test]
fn an_empty_or_failed_mapping_is_an_error() {
    let f = memfd(4096);
    assert!(unsafe { Mapping::new(f.as_fd(), 0, 0) }.is_err());
    // an offset that is not page aligned: mmap refuses it
    assert!(unsafe { Mapping::new(f.as_fd(), 1, 4096) }.is_err());
    assert!(unsafe { Mapping::new(f.as_fd(), u64::MAX, 4096) }.is_err());
}

#[test]
fn unmapping_says_whether_it_worked() {
    let f = memfd(4096);
    let mut m = unsafe { Mapping::new(f.as_fd(), 0, 4096) }.unwrap();
    let ptr = NonNull::new(m.bytes().as_mut_ptr()).unwrap();
    // the test unmaps it itself
    std::mem::forget(m);
    // an address that is not page aligned: munmap refuses it
    let off = NonNull::new(ptr.as_ptr().wrapping_add(1)).unwrap();
    assert!(unsafe { unmap(off, 4096) }.is_err());
    assert!(unsafe { unmap(ptr, 4096) }.is_ok());
}
