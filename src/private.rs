use rustix::fd::OwnedFd;
use rustix::fs::{FileType, Mode, OFlags, fstat, openat};
use rustix::process::getuid;
use std::fs::File;
use std::io::{self, Read};

pub const READ: OFlags = OFlags::RDONLY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK)
    .union(OFlags::CLOEXEC);

pub fn private_directory(fd: &OwnedFd) -> io::Result<()> {
    let stat = fstat(fd)?;
    if stat.st_uid != getuid().as_raw() || stat.st_mode & 0o077 != 0 {
        return Err(io::Error::other(
            "private directory must be private and owned",
        ));
    }
    Ok(())
}

pub fn owned_file(dir: &OwnedFd, name: &str) -> io::Result<File> {
    let fd = openat(dir, name, READ, Mode::empty())?;
    let stat = fstat(&fd)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile
        || stat.st_nlink != 1
        || stat.st_uid != getuid().as_raw()
    {
        return Err(io::Error::other(
            "expected an owned regular file with one link",
        ));
    }
    Ok(File::from(fd))
}

pub fn bounded(file: &File, limit: u64) -> io::Result<Vec<u8>> {
    let size = file.metadata()?.len();
    if size > limit {
        return Err(io::Error::other("file exceeds transport limit"));
    }
    let mut bytes = Vec::with_capacity(size as usize + 1);
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::other("file exceeds transport limit"));
    }
    Ok(bytes)
}
