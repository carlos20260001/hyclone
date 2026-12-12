//! Images and the information a team registers about itself (R2c), as the
//! C++ server keeps them (`image.cpp`, `process.cpp`).

/// The longest image path an image keeps, in bytes: `B_PATH_NAME_LENGTH`
/// less the NUL.
pub const MAX_IMAGE_NAME: usize = haiku_abi::B_PATH_NAME_LENGTH.unsigned_abs() as usize - 1;

/// The most images one team may register. The C++ server has no limit;
/// this one bounds what a team can make the server hold (about 1 KiB per
/// image).
pub const MAX_IMAGES: usize = 16_384;

/// An image (an executable, library or add-on) loaded into a team, as its
/// loader registered it (`haiku_extended_image_info`). The server records
/// the path; it never opens it. Addresses are guest addresses, kept as
/// integers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Image {
    /// `B_APP_IMAGE` and so on.
    pub kind: u32,
    /// Load sequence number.
    pub sequence: i32,
    /// Initialization order.
    pub init_order: i32,
    /// Address of the init routine.
    pub init_routine: u64,
    /// Address of the term routine.
    pub term_routine: u64,
    /// The file's device.
    pub device: i32,
    /// The file's node.
    pub node: i64,
    /// The file's path: bytes, up to the first NUL, at most
    /// [`MAX_IMAGE_NAME`].
    pub name: Vec<u8>,
    /// Text segment address.
    pub text: u64,
    /// Data segment address.
    pub data: u64,
    /// Text segment size.
    pub text_size: i32,
    /// Data segment size.
    pub data_size: i32,
    /// API version the image was built for.
    pub api_version: i32,
    /// ABI the image was built for.
    pub abi: i32,
    /// Load address minus link address.
    pub text_delta: i64,
    /// Address of the symbol table.
    pub symbol_table: u64,
    /// Address of the symbol hash table.
    pub symbol_hash: u64,
    /// Address of the string table.
    pub string_table: u64,
}

/// A name as an image keeps it: up to the first NUL, at most
/// [`MAX_IMAGE_NAME`] bytes.
#[must_use]
pub fn image_name(name: &[u8]) -> Vec<u8> {
    let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
    name[..end.min(MAX_IMAGE_NAME)].to_vec()
}

/// What a team says about itself (`register_team_info`, `haiku_team_info`),
/// less its id, which the server knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TeamInfo {
    /// Threads, as registered (the server reports its own count).
    pub thread_count: i32,
    /// Images, as registered (the server reports its own count).
    pub image_count: i32,
    /// Areas, as registered.
    pub area_count: i32,
    /// The debugger nub thread, or -1.
    pub debugger_nub_thread: i32,
    /// The debugger nub port, or -1.
    pub debugger_nub_port: i32,
    /// Argument count.
    pub argc: i32,
    /// The arguments, space-separated, NUL-terminated if they fit.
    pub args: [u8; 64],
    /// The guest user id.
    pub uid: u32,
    /// The guest group id.
    pub gid: u32,
}

impl TeamInfo {
    /// What a team reports before it registers anything (the C++
    /// `Process` constructor): its ids, no debugger, nothing else.
    #[must_use]
    pub fn new(uid: u32, gid: u32) -> Self {
        Self {
            thread_count: 0,
            image_count: 0,
            area_count: 0,
            debugger_nub_thread: -1,
            debugger_nub_port: -1,
            argc: 0,
            args: [0; 64],
            uid,
            gid,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_IMAGE_NAME, image_name};

    #[test]
    fn names_stop_at_nul_and_the_limit() {
        assert_eq!(image_name(b"/bin/sh\0junk"), b"/bin/sh");
        assert_eq!(image_name(&[b'x'; 2000]).len(), MAX_IMAGE_NAME);
    }
}
