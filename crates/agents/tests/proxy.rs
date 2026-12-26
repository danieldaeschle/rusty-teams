//! In a file of its own: the proxy is set for the whole process.

use agents::{AgentBackend, AgentProfile, list_models};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Answers one request, and returns what was asked.
async fn answer(listener: TcpListener) -> String {
    let (mut stream, _) = listener.accept().await.unwrap();
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        request.push(stream.read_u8().await.unwrap());
    }
    let body = r#"{"data":[{"id":"model"}]}"#;
    let head = "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-type: application/json";
    let response = format!("{head}\r\ncontent-length: {}\r\n\r\n{body}", body.len());
    stream.write_all(response.as_bytes()).await.unwrap();
    String::from_utf8(request).unwrap()
}

#[test]
fn a_request_to_this_computer_does_not_go_to_the_proxy_of_the_environment() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let bind = || runtime.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    let (server, proxy) = (bind(), bind());
    let port = server.local_addr().unwrap().port();
    let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
    // SAFETY: no other thread of this process runs yet that reads the environment.
    unsafe {
        std::env::set_var("http_proxy", &proxy_url);
        std::env::set_var("HTTP_PROXY", &proxy_url);
        std::env::remove_var("no_proxy");
        std::env::remove_var("NO_PROXY");
    }
    let api = |base_url: String| AgentProfile {
        backend: AgentBackend::OpenAi {
            base_url,
            model: "model".to_owned(),
            api_key: "key".to_owned(),
        },
        ..AgentProfile::default()
    };
    runtime.block_on(async {
        let local = api(format!("http://127.0.0.1:{port}/v1"));
        let (models, asked) = tokio::join!(list_models(&local), async {
            tokio::select! {
                asked = answer(server) => asked,
                _ = proxy.accept() => panic!("the proxy was asked"),
            }
        });
        assert_eq!(models.unwrap(), ["model"]);
        assert!(asked.starts_with("GET /v1/models "), "{asked}");
        // Any other computer is still asked through it.
        let other = api("http://models.example/v1".to_owned());
        let (models, asked) = tokio::join!(list_models(&other), answer(proxy));
        assert_eq!(models.unwrap(), ["model"]);
        assert!(
            asked.starts_with("GET http://models.example/v1/models "),
            "{asked}"
        );
    });
}
