//! テスト用の小さな HTTP サーバー(本物の llama-server の代わり)。
//! src/engine/tests.rs の `serve` と同じもの(単体テストと統合テストでは共有できないため写し)。

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;

/// 応答を順に返すサーバー。受け取った本文(リクエスト)を返す。
pub fn serve(responses: Vec<(u16, String)>) -> (String, std::thread::JoinHandle<Vec<String>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1/chat/completions", l.local_addr().unwrap());
    let h = std::thread::spawn(move || {
        let mut bodies = Vec::new();
        for (code, body) in responses {
            let (stream, _) = l.accept().unwrap();
            let mut r = BufReader::new(stream);
            let mut len = 0usize;
            loop {
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap();
                }
            }
            let mut buf = vec![0; len];
            r.read_exact(&mut buf).unwrap();
            bodies.push(String::from_utf8(buf).unwrap());
            let mut s = r.into_inner();
            write!(
                s,
                "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
        bodies
    });
    (url, h)
}

/// llama-server の形の応答。`files` は (パス, 中身)。
pub fn llm_files_reply(files: &[(&str, &str)]) -> String {
    let f: Vec<_> = files
        .iter()
        .map(|(p, c)| serde_json::json!({"path": p, "content": c}))
        .collect();
    let content = serde_json::json!({ "files": f }).to_string();
    serde_json::json!({
        "choices": [{"message": {"role": "assistant", "content": content}}],
        "usage": {"prompt_tokens": 10, "completion_tokens": 5}
    })
    .to_string()
}
