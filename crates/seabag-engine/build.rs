fn main() {
    // libarchive is linked dynamically; the package of the distribution gets the security updates.
    if let Err(error) = pkg_config::Config::new().atleast_version("3.6").probe("libarchive") {
        panic!("libarchive is needed (Debian and Ubuntu: libarchive-dev): {error}");
    }
}
