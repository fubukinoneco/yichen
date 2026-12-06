//! Bounded owned SQLite images only. No paths, SQL, identity, or permissions.
use std::ptr::NonNull;

use rusqlite::{Connection, DatabaseName, serialize::OwnedData};

pub const MAX_IMAGE_BYTES: usize = 67_108_864;

#[derive(Debug)]
pub enum ImageError {
    InvalidSize,
    AllocationFailed,
    Sqlite(rusqlite::Error),
}

impl std::fmt::Display for ImageError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidSize => formatter.write_str("sqlite_image.invalid_size"),
            Self::AllocationFailed => formatter.write_str("sqlite_image.allocation_failed"),
            Self::Sqlite(_) => formatter.write_str("sqlite_image.unavailable"),
        }
    }
}
impl std::error::Error for ImageError {}

/// SQLite owns its bounded copy until connection close. Its allocator frees
/// the image; this API does not promise that SQLite's heap is zeroized.
pub fn open_readonly_image(bytes: &[u8], maximum_bytes: usize) -> Result<Connection, ImageError> {
    if bytes.is_empty()
        || bytes.len() > maximum_bytes
        || bytes.len() > MAX_IMAGE_BYTES
        || i64::try_from(bytes.len()).is_err()
    {
        return Err(ImageError::InvalidSize);
    }
    let mut connection = Connection::open_in_memory().map_err(ImageError::Sqlite)?;
    // SAFETY: SQLite's allocator returns either null or a uniquely owned,
    // suitably aligned allocation of exactly this positive, bounded length.
    let allocation = unsafe { rusqlite::ffi::sqlite3_malloc64(bytes.len() as u64) };
    let allocation = NonNull::new(allocation.cast::<u8>()).ok_or(ImageError::AllocationFailed)?;
    // SAFETY: the live source slice and fresh SQLite allocation cannot overlap;
    // both are valid for bytes.len(). Ownership moves exactly once to OwnedData.
    let owned = unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), allocation.as_ptr(), bytes.len());
        OwnedData::from_raw_nonnull(allocation, bytes.len())
    };
    // FREEONCLOSE owns the buffer even on SQLite's deserialize failure path.
    // Do not free it again after the safe API has consumed OwnedData.
    connection
        .deserialize(DatabaseName::Main, owned, true)
        .map_err(ImageError::Sqlite)?;
    Ok(connection)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_image_owns_its_copy_is_readonly_and_closes_without_source_lifetime() {
        let source = Connection::open_in_memory().unwrap();
        source.execute_batch("CREATE TABLE material(body TEXT); INSERT INTO material VALUES('synthetic snapshot');").unwrap();
        let image = source.serialize(DatabaseName::Main).unwrap().to_vec();
        let connection = open_readonly_image(&image, image.len()).unwrap();
        drop(image);
        drop(source);
        assert_eq!(
            connection
                .query_row("SELECT body FROM material", [], |row| row
                    .get::<_, String>(0))
                .unwrap(),
            "synthetic snapshot"
        );
        assert!(
            connection
                .execute("INSERT INTO material VALUES('prohibited')", [])
                .is_err()
        );
        connection.close().unwrap();
    }

    #[test]
    fn invalid_and_over_budget_images_fail_without_borrowed_or_caller_owned_heap() {
        assert!(matches!(
            open_readonly_image(&[], 1),
            Err(ImageError::InvalidSize)
        ));
        assert!(matches!(
            open_readonly_image(&[0; 16], 15),
            Err(ImageError::InvalidSize)
        ));
        let invalid = [0; 128];
        match open_readonly_image(&invalid, invalid.len()) {
            Ok(connection) => assert!(
                connection
                    .prepare("SELECT name FROM sqlite_master")
                    .is_err()
            ),
            Err(ImageError::Sqlite(_)) => {}
            Err(error) => panic!("unexpected invalid-image result: {error}"),
        }
    }
}
