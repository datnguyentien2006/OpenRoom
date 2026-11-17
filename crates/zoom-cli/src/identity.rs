//! Product identity, kept in one place so a rename stays cheap.
//!
//! The canonical record is [`IDENTITY.toml`](../../../IDENTITY.toml) at the
//! repository root; the constants here are what the user-facing binaries print.
//! Crate names and binary names in `Cargo.toml` cannot be parametrised, so the
//! identity file also carries the checklist of files a rename must touch.

/// The product's display name.
pub const DISPLAY_NAME: &str = "Zoom Rust";

/// Name of the server binary.
pub const SERVER_BIN: &str = "zoomd";

/// Name of the client binary.
pub const CLIENT_BIN: &str = "zoom";

/// The version string a binary reports for `--version`.
pub fn version(bin: &str) -> String {
    format!("{DISPLAY_NAME} {bin} {}", env!("CARGO_PKG_VERSION"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_line_names_the_product_and_the_binary() {
        assert_eq!(version(SERVER_BIN), format!("{DISPLAY_NAME} zoomd {}", env!("CARGO_PKG_VERSION")));
    }
}
