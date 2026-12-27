//! The key that only the Mac app knows. Answers need it, so that an agent cannot approve its own requests by mistake.
//! The app makes a new key whenever it starts, and leaves only the hash where the service can read it.
use std::path::Path;

use sha2::{Digest, Sha256};

pub const HEADER: &str = "x-hanabotti-key";
pub const FILE_NAME: &str = "app-key";

fn hash(key: &str) -> String {
    Sha256::digest(key.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Reads the file each time, because the app may have started again.
pub fn is_valid(file: &Path, key: Option<&str>) -> bool {
    let (Some(key), Ok(expected)) = (key, std::fs::read_to_string(file)) else { return false };
    hash(key) == expected.trim()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_key_of_the_file_is_valid() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join(FILE_NAME);
        assert!(!is_valid(&file, Some("abc")));
        // The well-known test vector, which the Swift side checks as well.
        std::fs::write(&file, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad\n").unwrap();
        assert!(is_valid(&file, Some("abc")));
        assert!(!is_valid(&file, Some("abd")) && !is_valid(&file, Some("")) && !is_valid(&file, None));
        std::fs::write(&file, "").unwrap();
        assert!(!is_valid(&file, Some("")));
    }
}
