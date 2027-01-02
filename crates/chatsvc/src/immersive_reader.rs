//! Immersive Reader: Teams web shows Microsoft's reader page in a frame and hands it the message.

use serde_json::{Value, json};

const PAGE: &str = "https://immersivereader.edu.svc.cloud.microsoft/relay/v1.0/reader?exitCallback=ImmersiveReader-Exit&sdkPlatform=js&sdkVersion=1.0.0&cookiePolicy=disable&cognitiveAppId=Teams";
const RESOURCE: &str = "https://immersivereader.cloud.microsoft";
const HTML: &str = "text/html";

/// What the reader reads. The sender and the subject are plain text.
pub struct Reading<'a> {
    pub sender: &'a str,
    pub sent_at: &'a str,
    pub subject: Option<&'a str>,
    pub body_html: &'a str,
}

/// The page, the resource of its token and the parts of the message, for the script around the frame.
pub fn reader_config(reading: &Reading) -> Value {
    let part = |content: String| json!({"content": content, "mimeType": HTML});
    let mut chunks = vec![part(format!(
        "{} {} <br/>",
        escape(reading.sender),
        escape(reading.sent_at)
    ))];
    if let Some(subject) = reading.subject.filter(|subject| !subject.is_empty()) {
        chunks.push(part(format!("<br/>{}<br/>", escape(subject))));
    }
    chunks.push(part(reading.body_html.to_owned()));
    json!({"url": PAGE, "resource": RESOURCE, "chunks": chunks})
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reader_gets_sender_subject_and_text_as_separate_parts() {
        let mut reading = Reading {
            sender: "Ada <Admin>",
            sent_at: "12:30",
            subject: Some("A & B"),
            body_html: "<p>Hello</p>",
        };
        let contents = |reading: &Reading| -> Vec<String> {
            let config = reader_config(reading);
            let chunks = config["chunks"].as_array().unwrap().clone();
            assert!(chunks.iter().all(|chunk| chunk["mimeType"] == "text/html"));
            chunks
                .iter()
                .map(|chunk| chunk["content"].as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(
            contents(&reading),
            [
                "Ada &lt;Admin&gt; 12:30 <br/>",
                "<br/>A &amp; B<br/>",
                "<p>Hello</p>"
            ]
        );
        reading.subject = None;
        assert_eq!(contents(&reading).len(), 2);
    }
}
