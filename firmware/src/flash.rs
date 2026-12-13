//! The SPI flash, shared by the settings store and firmware updates. Both run on the
//! thread-mode executor; the async mutex only serialises them.

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::Mutex;
use embedded_storage::nor_flash::{NorFlashError, NorFlashErrorKind};
use embedded_storage_async::nor_flash::{ErrorType, NorFlash, ReadNorFlash};
use esp_bootloader_esp_idf::partitions::{self, AppPartitionSubType, PARTITION_TABLE_MAX_LEN, PartitionType};
use esp_hal::Blocking;
use esp_hal::flash::Flash;

pub static FLASH: Mutex<CriticalSectionRawMutex, Option<Flash<'static, Blocking>>> = Mutex::new(None);

pub const SECTOR: u32 = Flash::SECTOR_SIZE;

/// Data partition labels of `partitions.csv`.
pub const SETTINGS: &str = "cc_cfg";
pub const PROVISION: &str = "cc_prov";

pub async fn init(flash: Flash<'static, Blocking>) {
    *FLASH.lock().await = Some(flash);
}

/// A partition's location.
#[derive(Debug, Clone, Copy)]
pub struct Part {
    pub offset: u32,
    pub len: u32,
}

/// Finds a partition by type.
pub async fn find(kind: PartitionType) -> Option<Part> {
    let mut guard = FLASH.lock().await;
    let flash = guard.as_mut()?;
    let mut buf = [0u8; PARTITION_TABLE_MAX_LEN];
    let table = partitions::read_partition_table(flash, &mut buf).ok()?;
    let e = table.find_partition(kind).ok()??;
    Some(Part {
        offset: e.offset(),
        len: e.len(),
    })
}

pub async fn find_data(label: &str) -> Option<Part> {
    let mut guard = FLASH.lock().await;
    let flash = guard.as_mut()?;
    let mut buf = [0u8; PARTITION_TABLE_MAX_LEN];
    let table = partitions::read_partition_table(flash, &mut buf).ok()?;
    table
        .iter()
        .find(|e| e.raw_type() == 1 && e.label_as_str() == label)
        .map(|e| Part {
            offset: e.offset(),
            len: e.len(),
        })
}

/// The OTA slot an update goes to.
pub async fn next_app_slot() -> Option<(Part, AppPartitionSubType)> {
    let slot = {
        let mut guard = FLASH.lock().await;
        let flash = guard.as_mut()?;
        let mut buf = [0u8; PARTITION_TABLE_MAX_LEN];
        let mut ota = esp_bootloader_esp_idf::ota_updater::OtaUpdater::new(flash, &mut buf).ok()?;
        ota.next_partition().ok()?.1
    };
    Some((find(PartitionType::App(slot)).await?, slot))
}

#[derive(Debug, Clone, Copy)]
pub struct Error(esp_hal::flash::Error);

impl NorFlashError for Error {
    fn kind(&self) -> NorFlashErrorKind {
        match self.0 {
            esp_hal::flash::Error::NotAligned => NorFlashErrorKind::NotAligned,
            esp_hal::flash::Error::OutOfBounds => NorFlashErrorKind::OutOfBounds,
            _ => NorFlashErrorKind::Other,
        }
    }
}

const BOUNCE_WORDS: usize = 64;

fn bytes_of(words: &[u32]) -> &[u8] {
    // `u8` accepts every bit pattern and has no alignment requirement.
    unsafe { core::slice::from_raw_parts(words.as_ptr().cast(), core::mem::size_of_val(words)) }
}

fn bytes_of_mut(words: &mut [u32]) -> &mut [u8] {
    // `u8` accepts every bit pattern and has no alignment requirement.
    unsafe { core::slice::from_raw_parts_mut(words.as_mut_ptr().cast(), core::mem::size_of_val(words)) }
}

/// `Flash` takes word slices in DRAM. Callers pass unaligned `[u8]` buffers.
pub async fn read(offset: u32, mut bytes: &mut [u8]) -> Result<(), Error> {
    let mut guard = FLASH.lock().await;
    let flash = guard.as_mut().ok_or(Error(esp_hal::flash::Error::IoError))?;
    let mut bounce = [0u32; BOUNCE_WORDS];
    let mut address = offset;
    while !bytes.is_empty() {
        let lead = (address % 4) as usize;
        let len = bytes.len().min(BOUNCE_WORDS * 4 - lead);
        let words = &mut bounce[..(lead + len).div_ceil(4)];
        flash.read(address - lead as u32, words).map_err(Error)?;
        let (head, tail) = bytes.split_at_mut(len);
        head.copy_from_slice(&bytes_of(words)[lead..][..len]);
        bytes = tail;
        address += len as u32;
    }
    Ok(())
}

pub async fn write(offset: u32, mut bytes: &[u8]) -> Result<(), Error> {
    if !offset.is_multiple_of(4) || !bytes.len().is_multiple_of(4) {
        return Err(Error(esp_hal::flash::Error::NotAligned));
    }
    let mut guard = FLASH.lock().await;
    let flash = guard.as_mut().ok_or(Error(esp_hal::flash::Error::IoError))?;
    let mut bounce = [0u32; BOUNCE_WORDS];
    let mut address = offset;
    while !bytes.is_empty() {
        let len = bytes.len().min(BOUNCE_WORDS * 4);
        let words = &mut bounce[..len / 4];
        let (head, tail) = bytes.split_at(len);
        bytes_of_mut(words).copy_from_slice(head);
        // Data or inactive OTA only. The running app partition stays mapped.
        unsafe { flash.write(address, words) }.map_err(Error)?;
        bytes = tail;
        address += len as u32;
    }
    Ok(())
}

pub async fn erase(from: u32, to: u32) -> Result<(), Error> {
    let mut guard = FLASH.lock().await;
    let flash = guard.as_mut().ok_or(Error(esp_hal::flash::Error::IoError))?;
    // Data or inactive OTA only. The running app partition stays mapped.
    unsafe { flash.erase(from, to) }.map_err(Error)
}

/// One partition as an async NOR flash starting at 0, for `sequential-storage`.
pub struct Region(pub Part);

impl ErrorType for Region {
    type Error = Error;
}

impl ReadNorFlash for Region {
    const READ_SIZE: usize = 4;

    async fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), Self::Error> {
        read(self.0.offset + offset, bytes).await
    }

    fn capacity(&self) -> usize {
        self.0.len as usize
    }
}

impl NorFlash for Region {
    const WRITE_SIZE: usize = 4;
    const ERASE_SIZE: usize = SECTOR as usize;

    async fn erase(&mut self, from: u32, to: u32) -> Result<(), Self::Error> {
        erase(self.0.offset + from, self.0.offset + to).await
    }

    async fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), Self::Error> {
        write(self.0.offset + offset, bytes).await
    }
}
