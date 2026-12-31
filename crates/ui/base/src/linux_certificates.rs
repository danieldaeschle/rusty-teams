//! Trust in a Flatpak what the computer trusts.

use std::path::Path;

/// The one file the TLS library reads instead of the sandbox's own list.
const FILE_ENV: &str = "SSL_CERT_FILE";
const DIR_ENV: &str = "SSL_CERT_DIR";
const HOST_ROOT: &str = "/run/host";
const LISTS: [&str; 3] = [
    // Debian, Ubuntu, Arch, Alpine
    "etc/ssl/certs/ca-certificates.crt",
    // Fedora, RHEL
    "etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
    // openSUSE
    "etc/ssl/ca-bundle.pem",
];

/// A company that reads the traffic puts its own certificate on the computer. The sandbox only
/// has the public ones, so every connection would fail with "UnknownIssuer". Call this before
/// the first thread starts.
pub fn trust_the_host() {
    let chosen = [FILE_ENV, DIR_ENV]
        .iter()
        .any(|name| std::env::var_os(name).is_some());
    if std::env::var_os("FLATPAK_ID").is_none() || chosen {
        return;
    }
    if let Some(list) = host_list(Path::new(HOST_ROOT)) {
        unsafe { std::env::set_var(FILE_ENV, list) };
    }
}

fn host_list(root: &Path) -> Option<std::path::PathBuf> {
    LISTS.iter().map(|list| root.join(list)).find(|list| {
        std::fs::read(list).is_ok_and(|text| {
            text.windows(BEGIN.len())
                .any(|part| part == BEGIN.as_bytes())
        })
    })
}

const BEGIN: &str = "-----BEGIN CERTIFICATE-----";

#[cfg(test)]
mod tests {
    use super::{BEGIN, host_list};

    #[test]
    fn the_first_list_with_certificates_counts() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(host_list(root.path()), None);
        let debian = root.path().join("etc/ssl/certs/ca-certificates.crt");
        let fedora = root
            .path()
            .join("etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem");
        for (list, text) in [(&debian, ""), (&fedora, BEGIN)] {
            std::fs::create_dir_all(list.parent().unwrap()).unwrap();
            std::fs::write(list, text).unwrap();
        }
        assert_eq!(
            host_list(root.path()),
            Some(fedora),
            "an empty list is none"
        );
        std::fs::write(&debian, format!("# company\n{BEGIN}\n")).unwrap();
        assert_eq!(host_list(root.path()), Some(debian));
    }
}
