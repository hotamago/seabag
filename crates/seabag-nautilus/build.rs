//! Finds the libraries the extension links against.

fn main() {
    for library in ["libnautilus-extension-4", "gtk4"] {
        pkg_config::Config::new().probe(library).unwrap_or_else(|error| {
            panic!("{library} is needed to build the GNOME Files extension: {error}")
        });
    }
}
