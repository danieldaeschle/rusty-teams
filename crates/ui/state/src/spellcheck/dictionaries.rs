use std::path::{Path, PathBuf};
use std::time::Duration;

use super::catalog::Language;

const REMOTE_ROOT: &str = "https://raw.githubusercontent.com/wooorm/dictionaries/8cfea406b505e4d7df52d5a19bce525df98c54ab/dictionaries";
const OWN_DIRECTORY: &str = "dictionaries";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DictionaryFiles {
    pub aff: PathBuf,
    pub dic: PathBuf,
}

fn system_directories() -> Vec<PathBuf> {
    let mut directories = Vec::new();
    if cfg!(target_os = "linux") {
        if let Some(home) = std::env::var_os("HOME") {
            directories.push(Path::new(&home).join(".local/share/hunspell"));
        }
        for path in [
            "/usr/share/hunspell",
            "/usr/share/myspell/dicts",
            "/usr/share/myspell",
            "/usr/local/share/hunspell",
        ] {
            directories.push(PathBuf::from(path));
        }
    }
    if cfg!(target_os = "macos") {
        if let Some(home) = std::env::var_os("HOME") {
            directories.push(Path::new(&home).join("Library/Spelling"));
        }
        directories.push(PathBuf::from("/Library/Spelling"));
    }
    directories
}

pub fn own_directory() -> Option<PathBuf> {
    app_base::support::local_data_dir().map(|root| root.join(OWN_DIRECTORY))
}

fn own_files(directory: &Path, language: &Language) -> DictionaryFiles {
    DictionaryFiles {
        aff: directory.join(format!("{}.aff", language.code)),
        dic: directory.join(format!("{}.dic", language.code)),
    }
}

fn existing(files: DictionaryFiles) -> Option<DictionaryFiles> {
    (files.aff.is_file() && files.dic.is_file()).then_some(files)
}

pub fn locate(language: &Language) -> Option<DictionaryFiles> {
    locate_in(language, &system_directories(), own_directory().as_deref())
}

fn locate_in(
    language: &Language,
    system: &[PathBuf],
    own: Option<&Path>,
) -> Option<DictionaryFiles> {
    system
        .iter()
        .flat_map(|directory| {
            language.system.iter().map(move |stem| DictionaryFiles {
                aff: directory.join(format!("{stem}.aff")),
                dic: directory.join(format!("{stem}.dic")),
            })
        })
        .find_map(existing)
        .or_else(|| own.and_then(|directory| existing(own_files(directory, language))))
}

fn is_set_line(line: &str) -> bool {
    line.trim()
        .strip_prefix("SET")
        .is_some_and(|rest| rest.starts_with(char::is_whitespace))
}

fn declared_encoding(aff: &[u8]) -> Option<&'static encoding_rs::Encoding> {
    aff.split(|byte| *byte == b'\n').find_map(|line| {
        let line = std::str::from_utf8(line).ok()?.trim();
        if !is_set_line(line) {
            return None;
        }
        let label = line.strip_prefix("SET")?.trim();
        let label = label.to_ascii_lowercase();
        let label = match label.as_str() {
            "microsoft-cp1251" => "windows-1251",
            "iscii-devanagari" => return None,
            other => other,
        };
        encoding_rs::Encoding::for_label(label.as_bytes())
    })
}

pub fn decode(aff: &[u8], dic: &[u8]) -> (String, String) {
    let encoding = declared_encoding(aff).unwrap_or(encoding_rs::UTF_8);
    let (aff, _, _) = encoding.decode(aff);
    let (dic, _, _) = encoding.decode(dic);
    let aff = aff
        .lines()
        .map(|line| if is_set_line(line) { "SET UTF-8" } else { line })
        .collect::<Vec<_>>()
        .join("\n");
    (aff, dic.into_owned())
}

pub fn load(files: &DictionaryFiles) -> Result<spellbook::Dictionary, String> {
    let aff = std::fs::read(&files.aff).map_err(|error| error.to_string())?;
    let dic = std::fs::read(&files.dic).map_err(|error| error.to_string())?;
    let (aff, dic) = decode(&aff, &dic);
    spellbook::Dictionary::new(&aff, &dic).map_err(|error| error.to_string())
}

pub async fn download(language: &'static Language) -> Result<DictionaryFiles, String> {
    let directory = own_directory().ok_or_else(|| "no data directory".to_owned())?;
    let client = reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(DOWNLOAD_TIMEOUT)
        .build()
        .map_err(|error| error.to_string())?;
    let fetch = |extension: &'static str| {
        let client = client.clone();
        let url = format!("{REMOTE_ROOT}/{}/index.{extension}", language.remote);
        async move {
            let response = client
                .get(&url)
                .send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(|error| error.to_string())?;
            response
                .bytes()
                .await
                .map(|bytes| bytes.to_vec())
                .map_err(|error| error.to_string())
        }
    };
    let aff = fetch("aff").await?;
    let dic = fetch("dic").await?;
    verify(&aff, language.sha256[0])?;
    verify(&dic, language.sha256[1])?;
    std::fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    let files = own_files(&directory, language);
    write_atomically(&files.aff, &aff)?;
    write_atomically(&files.dic, &dic)?;
    Ok(files)
}

fn verify(bytes: &[u8], expected: &str) -> Result<(), String> {
    use sha2::Digest as _;
    let actual: String = sha2::Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    if actual == expected {
        Ok(())
    } else {
        Err(format!(
            "checksum mismatch: expected {expected}, got {actual}"
        ))
    }
}

fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write as _;
    let mut partial = path.as_os_str().to_owned();
    partial.push(".part");
    let partial = PathBuf::from(partial);
    let mut file = std::fs::File::create(&partial).map_err(|error| error.to_string())?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| error.to_string())?;
    std::fs::rename(&partial, path).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::{decode, locate_in, own_files, verify};
    use crate::spellcheck::catalog::find;

    #[test]
    fn a_latin2_dictionary_reads_as_utf8() {
        let aff = b"SET\tISO8859-2\nTRY abc\n";
        let dic = b"1\nzaj\xb1c\n";
        let (aff, dic) = decode(aff, dic);
        assert!(aff.starts_with("SET UTF-8\n"));
        assert_eq!(dic, "1\nzając\n");
        let dictionary = spellbook::Dictionary::new(&aff, &dic).expect("dictionary");
        assert!(dictionary.check("zając"));
    }

    #[test]
    fn a_download_must_match_its_checksum() {
        let empty = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        assert!(verify(b"", empty).is_ok());
        assert!(verify(b"tampered", empty).is_err());
    }

    #[test]
    fn the_system_copy_wins_over_the_downloaded_one() {
        let root = tempfile::tempdir().expect("tempdir");
        let system = root.path().join("system");
        let own = root.path().join("own");
        std::fs::create_dir_all(&system).expect("system dir");
        std::fs::create_dir_all(&own).expect("own dir");
        let polish = find("pl").expect("pl");
        let downloaded = own_files(&own, polish);
        std::fs::write(&downloaded.aff, "SET UTF-8\n").expect("aff");
        std::fs::write(&downloaded.dic, "0\n").expect("dic");
        let systems = [system.clone()];
        assert_eq!(locate_in(polish, &systems, Some(&own)), Some(downloaded));
        std::fs::write(system.join("pl_PL.aff"), "SET UTF-8\n").expect("aff");
        std::fs::write(system.join("pl_PL.dic"), "0\n").expect("dic");
        assert_eq!(
            locate_in(polish, &systems, Some(&own)).map(|files| files.aff),
            Some(system.join("pl_PL.aff"))
        );
    }
}
