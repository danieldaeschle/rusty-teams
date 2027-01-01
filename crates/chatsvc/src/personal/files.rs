//! Files of a personal account: they go to "Microsoft Teams Chat Files" in the sender's OneDrive
//! and are shared with a link when the message is sent. All requests run in the page, which keeps
//! the token.

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Value, json};
use session::{ApiResponse, App, Session};

use super::cookie_fetch::PERSONAL_COOKIE_FETCH;
use super::media::unique_id;
use super::protocol::{PersonalOperation, PersonalProtocol};
use crate::ams::upload_allowance;
use crate::error::{Error, Result};
use crate::messages::ensure_success;
use crate::pins::transport::skype_fetch_answer;

const DRIVE: &str = "https://graph.microsoft.com/v1.0/me/drive";
const FOLDER: &str = "Microsoft Teams Chat Files";
/// Teams web sends a file up to this size in one request.
const ONE_REQUEST_BYTES: usize = 4 * 1024 * 1024;
const PART_BYTES: usize = 10 * 1024 * 1024;
const PAGE_ALLOWANCE: Duration = Duration::from_secs(55);

/// A file in the sender's OneDrive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonalFile {
    pub item_id: String,
    pub drive_id: String,
    /// The GUID other people download it by.
    pub unique_id: String,
    pub name: String,
    pub url: String,
}

/// The link the people of a chat open a file with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonalShareLink {
    pub url: String,
    pub id: Option<String>,
}

/// Such an upload cannot be stopped half way: the page finishes it.
pub fn goes_in_one_request(bytes: &[u8]) -> bool {
    bytes.len() <= ONE_REQUEST_BYTES
}

pub async fn upload_file(
    session: &Session,
    name: &str,
    bytes: &[u8],
    progress: impl Fn(u8),
) -> Result<PersonalFile> {
    PersonalProtocol::new().ensure_researched(PersonalOperation::UploadDocument)?;
    if goes_in_one_request(bytes) {
        let answer = run(session, one_request(name, bytes), upload_allowance(bytes)).await?;
        return uploaded_file(&answer.body);
    }
    let started = run(session, session_request(name), Duration::ZERO).await?;
    let upload_url = started.body["uploadUrl"]
        .as_str()
        .filter(|url| url.starts_with("https://"))
        .ok_or_else(|| Error::UnexpectedAnswer("no upload URL in the answer".into()))?;
    let mut last = Value::Null;
    for first in (0..bytes.len()).step_by(PART_BYTES) {
        let part = &bytes[first..(first + PART_BYTES).min(bytes.len())];
        let request = part_request(upload_url, part, first, bytes.len());
        last = run(session, request, upload_allowance(part)).await?.body;
        progress(((first + part.len()) * 100 / bytes.len()) as u8);
    }
    uploaded_file(&last)
}

pub async fn share_file(session: &Session, item_id: &str) -> Result<PersonalShareLink> {
    let answer = run(session, share_request(item_id), Duration::ZERO).await?;
    let url = answer.body["link"]["webUrl"]
        .as_str()
        .filter(|url| url.starts_with("https://"))
        .ok_or_else(|| Error::UnexpectedAnswer("no link in the answer".into()))?;
    Ok(PersonalShareLink {
        url: url.to_owned(),
        id: answer.body["shareId"].as_str().map(str::to_owned),
    })
}

pub async fn delete_file(session: &Session, item_id: &str) -> Result<()> {
    run(session, delete_request(item_id), Duration::ZERO).await?;
    Ok(())
}

async fn run(session: &Session, mut args: Value, allowance: Duration) -> Result<ApiResponse> {
    // A little less than the caller below waits, so the page's own answer arrives.
    args["timeoutMs"] = json!((PAGE_ALLOWANCE + allowance).as_millis() as u64);
    let answer = session
        .with_independent_page_queue()
        .run_page_script_allowing(
            App::Personal,
            &PERSONAL_COOKIE_FETCH,
            &args,
            allowance,
            true,
        )
        .await?;
    let answer = skype_fetch_answer(answer);
    ensure_success(&answer)?;
    Ok(answer)
}

fn encoded(segment: &str) -> String {
    utf8_percent_encode(segment, NON_ALPHANUMERIC).to_string()
}

fn path_of(name: &str) -> String {
    format!("{DRIVE}/root:/{}/{}:", encoded(FOLDER), encoded(name))
}

/// Tells OneDrive what the request is for, as Teams web does.
fn upload_headers(name: &str) -> Value {
    let mut headers = json!({"ScenarioType": "AUO", "Scenario": "UploadFile_TeamsMSAFile"});
    let extension = name.rsplit_once('.').map(|(stem, extension)| {
        let kept = extension
            .chars()
            .filter(|letter| letter.is_ascii_alphanumeric() || matches!(letter, '_' | '-'));
        (stem, kept.collect::<String>().to_uppercase())
    });
    if let Some((stem, extension)) = extension
        && !stem.is_empty()
        && !extension.is_empty()
    {
        headers["FileExtension"] = json!(extension);
    }
    headers
}

fn one_request(name: &str, bytes: &[u8]) -> Value {
    let mut headers = upload_headers(name);
    headers["prefer"] = json!("pacToken=N");
    json!({
        "authMode": "personal_graph",
        "method": "PUT",
        "url": format!(
            "{}/content?@microsoft.graph.conflictBehavior=rename&select=*,sharepointIds",
            path_of(name)
        ),
        "headers": headers,
        "base64": STANDARD.encode(bytes),
    })
}

fn session_request(name: &str) -> Value {
    let mut headers = upload_headers(name);
    headers["Content-Type"] = json!("application/json");
    json!({
        "authMode": "personal_graph",
        "method": "POST",
        "url": format!("{}/createUploadSession", path_of(name)),
        "headers": headers,
        "body": {"item": {"@microsoft.graph.conflictBehavior": "rename", "name": name}},
    })
}

fn part_request(upload_url: &str, part: &[u8], first: usize, total: usize) -> Value {
    let last = first + part.len() - 1;
    json!({
        "authMode": "upload_part",
        "url": format!("{upload_url}&select=*,sharepointIds"),
        "headers": {"Content-Range": format!("bytes {first}-{last}/{total}")},
        "base64": STANDARD.encode(part),
    })
}

fn share_request(item_id: &str) -> Value {
    json!({
        "authMode": "personal_graph",
        "method": "POST",
        "url": format!(
            "https://graph.microsoft.com/v1.0/drive/items/{}/createLink",
            encoded(item_id)
        ),
        "headers": {
            "Content-Type": "application/json",
            "Scenario": "Share_TeamsMSA",
            "ScenarioType": "AUO",
        },
        "body": {"type": "edit"},
    })
}

fn delete_request(item_id: &str) -> Value {
    json!({
        "authMode": "personal_graph",
        "method": "DELETE",
        "url": format!("{DRIVE}/items/{}", encoded(item_id)),
        "headers": {"ScenarioType": "AUO"},
    })
}

fn uploaded_file(item: &Value) -> Result<PersonalFile> {
    let text = |pointer: &str| {
        item.pointer(pointer)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
    };
    let missing = |what: &str| Error::UnexpectedAnswer(format!("an uploaded file without {what}"));
    let item_id = text("/id").ok_or_else(|| missing("id"))?;
    let name = text("/name").ok_or_else(|| missing("name"))?;
    let url = match (
        text("/sharepointIds/siteUrl"),
        text("/parentReference/name"),
    ) {
        (Some(site), Some(folder)) => format!("{site}/Documents/{folder}/{name}"),
        _ => text("/webUrl")
            .ok_or_else(|| missing("address"))?
            .to_owned(),
    };
    Ok(PersonalFile {
        item_id: item_id.to_owned(),
        drive_id: text("/parentReference/driveId")
            .unwrap_or_default()
            .to_owned(),
        unique_id: text("/sharepointIds/listItemUniqueId")
            .map_or_else(|| unique_id(item_id), str::to_owned),
        name: name.to_owned(),
        url,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs the page script with these arguments: its answer and what it asked the services.
    fn in_page(args: &Value) -> Value {
        let script = format!(
            r#"{page}
            const token = (secret, target) => [secret, {{credentialType: 'AccessToken', tokenType: 'Bearer', secret,
              homeAccountId: 'home-a', expiresOn: String(Date.now() / 1000 + 3600), target}}];
            const asked = [];
            global.fetch = async (url, init) => {{
              asked.push([init.method, url, init.headers.Authorization ?? null, init.body ? Buffer.from(init.body).toString() : null]);
              return new Response('{{}}');
            }};
            const args = {args};
            sealedPage([token('mail', 'https://graph.microsoft.com/user.read'), token('files', 'https://graph.microsoft.com/files.readwrite')])
              .then(async () => {{ {fetch} }})
              .then((answer) => process.stdout.write(JSON.stringify([answer.status, asked])));"#,
            page = include_str!("../../../session/tests/sealed_page.js"),
            fetch = *PERSONAL_COOKIE_FETCH,
        );
        let output = std::process::Command::new("node")
            .args(["-e", &script])
            .output()
            .expect("node runs the Teams Free page script");
        serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&output.stderr)))
    }

    #[test]
    fn a_small_file_goes_up_in_one_request() {
        assert_eq!(
            in_page(&one_request("a plan.txt", b"hello")),
            json!([
                200,
                [[
                    "PUT",
                    "https://graph.microsoft.com/v1.0/me/drive/root:/Microsoft%20Teams%20Chat%20Files/a%20plan%2Etxt:/content?@microsoft.graph.conflictBehavior=rename&select=*,sharepointIds",
                    "Bearer files",
                    "hello"
                ]]
            ])
        );
        let headers = &one_request("a plan.txt", b"hello")["headers"];
        assert_eq!(headers["FileExtension"], "TXT");
        assert_eq!(headers["prefer"], "pacToken=N");
        assert!(upload_headers("README").get("FileExtension").is_none());
        assert!(upload_headers(".env").get("FileExtension").is_none());
    }

    #[test]
    fn a_part_of_a_large_file_goes_up_without_the_token() {
        let request = part_request("https://upload.example/session?id=1", b"world", 5, 10);
        assert_eq!(request["headers"]["Content-Range"], "bytes 5-9/10");
        assert_eq!(
            in_page(&request),
            json!([
                200,
                [[
                    "PUT",
                    "https://upload.example/session?id=1&select=*,sharepointIds",
                    null,
                    "world"
                ]]
            ])
        );
    }

    #[test]
    fn a_file_is_shared_with_a_link_that_lets_people_edit() {
        assert_eq!(
            in_page(&share_request("ABC!s1")),
            json!([
                200,
                [[
                    "POST",
                    "https://graph.microsoft.com/v1.0/drive/items/ABC%21s1/createLink",
                    "Bearer files",
                    "{\"type\":\"edit\"}"
                ]]
            ])
        );
    }

    #[test]
    fn the_files_token_goes_only_to_the_drive() {
        for url in [
            "https://graph.microsoft.com/v1.0/me/messages",
            "https://graph.microsoft.com.example/v1.0/me/drive/items/1",
            "http://graph.microsoft.com/v1.0/me/drive/items/1",
        ] {
            let args = json!({"authMode": "personal_graph", "method": "GET", "url": url});
            assert_eq!(in_page(&args), json!([0, []]), "{url}");
        }
    }

    #[test]
    fn an_uploaded_file_is_known_by_its_address_and_guid() {
        let item = json!({
            "id": "0123456789ABCDEF!s11111111222233334444555555555555",
            "name": "notes 1.txt",
            "webUrl": "https://onedrive.live.com/x",
            "parentReference": {"driveId": "0123456789ABCDEF", "name": "Microsoft Teams Chat Files"},
            "sharepointIds": {
                "siteUrl": "https://example.com/personal/0123456789abcdef",
                "listItemUniqueId": "11111111-2222-3333-4444-555555555555",
            },
        });
        let file = uploaded_file(&item).unwrap();
        assert_eq!(
            file.url,
            "https://example.com/personal/0123456789abcdef/Documents/Microsoft Teams Chat Files/notes 1.txt"
        );
        assert_eq!(file.unique_id, "11111111-2222-3333-4444-555555555555");

        let mut short = item.clone();
        short["sharepointIds"] = Value::Null;
        let file = uploaded_file(&short).unwrap();
        assert_eq!(file.url, "https://onedrive.live.com/x");
        assert_eq!(file.unique_id, "11111111-2222-3333-4444-555555555555");
        assert!(uploaded_file(&json!({"name": "x"})).is_err());
    }
}
