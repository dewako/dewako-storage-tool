//! A disk, a virtual disk or a test image, read and written at byte offsets.
//!
//! Offsets and lengths are whole sectors on real disks; images accept anything.
use std::io;
#[cfg(test)]
use std::sync::Mutex;

pub trait Device: Send + Sync {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()>;
    fn write_at(&self, offset: u64, buf: &[u8]) -> io::Result<()>;
    /// Makes every completed write durable (the drive's own cache included).
    fn flush(&self) -> io::Result<()>;
    fn len(&self) -> u64;
    /// The logical sector size.
    fn sector(&self) -> u64;

    fn read_vec(&self, offset: u64, length: usize) -> io::Result<Vec<u8>> {
        let mut buf = vec![0u8; length];
        self.read_at(offset, &mut buf)?;
        Ok(buf)
    }

    /// Reads any byte range, by reading the whole sectors around it: raw disks accept
    /// only sector-aligned requests.
    fn read_span(&self, offset: u64, length: usize) -> io::Result<Vec<u8>> {
        let s = self.sector().max(1);
        let start = offset / s * s;
        let end = (offset + length as u64).div_ceil(s) * s;
        let whole = self.read_vec(start, (end - start) as usize)?;
        let from = (offset - start) as usize;
        Ok(whole[from..from + length].to_vec())
    }
}

/// Plain words for the errors Windows gives when a drive stops answering or drops off
/// its connection in the middle of a job, which is a hardware matter, not the data's.
pub fn hardware_hint(e: &io::Error) -> &'static str {
    match e.raw_os_error() {
        // ERROR_NO_SUCH_DEVICE, ERROR_DEVICE_NOT_CONNECTED, ERROR_DEV_NOT_EXIST, ERROR_NOT_READY
        Some(433 | 1167 | 55 | 21) => {
            " The drive stopped answering and Windows removed it, so nothing more could be written. \
             This comes from the drive or its connection, not from the backup: a drive that fails at the same place again \
             is likely worn or damaged. Check its health (SMART), try another cable or port, or use another drive. \
             The job can be continued from Interrupted jobs once the drive answers again (restart the PC first)."
        }
        // ERROR_CRC, ERROR_IO_DEVICE, ERROR_DEVICE_HARDWARE_ERROR, ERROR_SECTOR_NOT_FOUND
        Some(23 | 1117 | 483 | 27) => {
            " The drive reported a hardware error at this place. It is likely worn or damaged: \
             check its health (SMART) and use another drive for this job."
        }
        _ => "",
    }
}

fn out_of_range() -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, "past the end of the device")
}

/// A disk image held in memory, for tests.
#[cfg(test)]
pub struct Memory {
    pub data: Mutex<Vec<u8>>,
    pub sector: u64,
}

#[cfg(test)]
impl Memory {
    pub fn new(bytes: u64, sector: u64) -> Memory {
        Memory { data: Mutex::new(vec![0u8; bytes as usize]), sector }
    }
    pub fn snapshot(&self) -> Vec<u8> {
        self.data.lock().unwrap().clone()
    }
}

#[cfg(test)]
impl Device for Memory {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let data = self.data.lock().unwrap();
        let end = offset as usize + buf.len();
        if end > data.len() {
            return Err(out_of_range());
        }
        buf.copy_from_slice(&data[offset as usize..end]);
        Ok(())
    }
    fn write_at(&self, offset: u64, buf: &[u8]) -> io::Result<()> {
        let mut data = self.data.lock().unwrap();
        let end = offset as usize + buf.len();
        if end > data.len() {
            return Err(out_of_range());
        }
        data[offset as usize..end].copy_from_slice(buf);
        Ok(())
    }
    fn flush(&self) -> io::Result<()> {
        Ok(())
    }
    fn len(&self) -> u64 {
        self.data.lock().unwrap().len() as u64
    }
    fn sector(&self) -> u64 {
        self.sector
    }
}

/// A file or a raw disk opened by Windows. Its length and sector size are given,
/// because a raw disk does not report them through the file system.
pub struct Disk {
    pub file: std::fs::File,
    pub length: u64,
    pub sector: u64,
}

impl Device for Disk {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let mut done = 0;
        while done < buf.len() {
            #[cfg(windows)]
            let n = std::os::windows::fs::FileExt::seek_read(&self.file, &mut buf[done..], offset + done as u64)?;
            #[cfg(unix)]
            let n = std::os::unix::fs::FileExt::read_at(&self.file, &mut buf[done..], offset + done as u64)?;
            if n == 0 {
                return Err(out_of_range());
            }
            done += n;
        }
        Ok(())
    }
    fn write_at(&self, offset: u64, buf: &[u8]) -> io::Result<()> {
        crate::disks::same_media(&self.file)?;
        let mut done = 0;
        while done < buf.len() {
            #[cfg(windows)]
            let n = std::os::windows::fs::FileExt::seek_write(&self.file, &buf[done..], offset + done as u64)?;
            #[cfg(unix)]
            let n = std::os::unix::fs::FileExt::write_at(&self.file, &buf[done..], offset + done as u64)?;
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::WriteZero, "the device took no data"));
            }
            done += n;
        }
        Ok(())
    }
    fn flush(&self) -> io::Result<()> {
        self.file.sync_all()
    }
    fn len(&self) -> u64 {
        self.length
    }
    fn sector(&self) -> u64 {
        self.sector
    }
}

/// A test device that models a drive with a volatile write cache and power loss.
///
/// Writes land in a cache until `flush`; `crash` keeps what was flushed and applies
/// only some of the cached writes, the last one perhaps torn halfway, as a drive
/// losing power might. A write can also be made to fail, as a disconnected drive does.
#[cfg(test)]
pub struct Unreliable {
    pub durable: Mutex<Vec<u8>>,
    pub cache: Mutex<Vec<(u64, Vec<u8>)>>,
    pub sector: u64,
    /// Writes left before every further write fails.
    pub writes_left: Mutex<Option<usize>>,
}

#[cfg(test)]
impl Unreliable {
    pub fn new(image: Vec<u8>, sector: u64) -> Unreliable {
        Unreliable { durable: Mutex::new(image), cache: Mutex::new(Vec::new()), sector, writes_left: Mutex::new(None) }
    }
    /// Power loss: keeps the first `keep` cached writes and half of the next one.
    pub fn crash(&self, keep: usize) -> Vec<u8> {
        let mut image = self.durable.lock().unwrap().clone();
        let cache = std::mem::take(&mut *self.cache.lock().unwrap());
        for (i, (at, data)) in cache.iter().enumerate() {
            let take = if i < keep { data.len() } else if i == keep { data.len() / 2 } else { 0 };
            image[*at as usize..*at as usize + take].copy_from_slice(&data[..take]);
        }
        image
    }
}

#[cfg(test)]
impl Device for Unreliable {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let data = self.durable.lock().unwrap();
        let end = offset as usize + buf.len();
        if end > data.len() {
            return Err(out_of_range());
        }
        buf.copy_from_slice(&data[offset as usize..end]);
        // Reads see cached writes, in order.
        for (at, w) in self.cache.lock().unwrap().iter() {
            let (a, b) = (*at as usize, *at as usize + w.len());
            let (from, to) = (a.max(offset as usize), b.min(end));
            if from < to {
                buf[from - offset as usize..to - offset as usize].copy_from_slice(&w[from - a..to - a]);
            }
        }
        Ok(())
    }
    fn write_at(&self, offset: u64, buf: &[u8]) -> io::Result<()> {
        let mut left = self.writes_left.lock().unwrap();
        if let Some(n) = left.as_mut() {
            if *n == 0 {
                return Err(io::Error::other("the device was disconnected"));
            }
            *n -= 1;
        }
        if offset as usize + buf.len() > self.durable.lock().unwrap().len() {
            return Err(out_of_range());
        }
        self.cache.lock().unwrap().push((offset, buf.to_vec()));
        Ok(())
    }
    fn flush(&self) -> io::Result<()> {
        if *self.writes_left.lock().unwrap() == Some(0) {
            return Err(io::Error::other("the device was disconnected"));
        }
        let cache = std::mem::take(&mut *self.cache.lock().unwrap());
        let mut image = self.durable.lock().unwrap();
        for (at, data) in cache {
            image[at as usize..at as usize + data.len()].copy_from_slice(&data);
        }
        Ok(())
    }
    fn len(&self) -> u64 {
        self.durable.lock().unwrap().len() as u64
    }
    fn sector(&self) -> u64 {
        self.sector
    }
}
