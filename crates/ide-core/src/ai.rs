//! Inline completion through a completion-model server that speaks the OpenAI-compatible completions API (a local
//! server on this machine or a hosted one). The prompt is filled-in-the-middle: the text before the caret, the text
//! after it and, when the project can offer them, a few signatures of the names the file already uses.
//!
//! ```text
//! <|fim_prefix|>// Adds the numbers.\nfn add(a: i32, b: i32) -> i32 {\n<|fim_suffix|>\n}<|fim_middle|>
//! ```
//!
//! The request runs on the calling thread (the app calls it from a worker) and is sent with `curl`, the same way the
//! `.http` client sends its requests. The answer is the raw continuation, cut at the model's end-of-completion mark.
//!
//! ```text
//! POST {endpoint}/completions  {"model": m, "prompt": ..., "max_tokens": 200, "temperature": 0.2, "stop": [...]}
//! ```

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// The base web address of the server a fresh configuration points at (the usual port of a local model server).
pub const DEFAULT_ENDPOINT: &str = "http://localhost:11434/v1";

/// Seconds the request may take in total; a small local model answers well within it, a slow one is not worth the wait.
pub const TIMEOUT_SECS: u64 = 30;

/// The most tokens an answer may have: a completion of a few lines, not a chapter.
const MAX_TOKENS: u32 = 200;

const TEMPERATURE: f32 = 0.2;

/// Seconds a chat answer may take: a conversation is waited for, not abandoned (a small model on a CPU is slow).
pub const CHAT_TIMEOUT_SECS: u64 = 300;

/// The characters of the text before the caret that go into the prompt (the part closest to the caret is kept).
const PREFIX_CHARS: usize = 12_000;

/// The characters of the text after the caret that go into the prompt.
const SUFFIX_CHARS: usize = 3_000;

/// The most characters of the project's signature notes that go into the prompt.
const NOTES_CHARS: usize = 2_000;

/// The marks the model may print to end its completion (or to start over); the answer stops at the first of them.
const END_MARKS: &[&str] = &["<|fim_end|>", "<|endoftext|>", "<|fim_prefix|>", "<|fim_suffix|>", "<|file_sep|>"];

/// The line `curl` ends what it prints with, carrying the HTTP status.
pub const MARK: &str = "@@light-ai@@";

/// One request to the server.
#[derive(Clone, Debug, PartialEq)]
pub struct Query {
    /// The base address, e.g. [`DEFAULT_ENDPOINT`]; `/completions` is appended unless the address already ends with it.
    pub endpoint: String,
    /// Access token for servers that ask for one; empty = no header.
    pub api_key: String,
    /// The name of the model the server completes with.
    pub model: String,
    /// The full filled-in-the-middle prompt, as [`fim_prompt`] builds it.
    pub prompt: String,
}

/// The parts of the file the prompt is built from: the notes are the project's signatures as lines, the prefix is the
/// text before the caret and the suffix the text after it.
pub struct Prompt<'a> {
    pub notes: &'a str,
    pub prefix: &'a str,
    pub suffix: &'a str,
}

/// The filled-in-the-middle prompt for the caret: the signatures the project offers as comment lines, then the text
/// before the caret (kept whole when it fits, otherwise its end) and the text after it (its beginning).
pub fn fim_prompt(prompt: &Prompt) -> String {
    let notes = head_chars(prompt.notes, NOTES_CHARS);
    let prefix = tail_chars(prompt.prefix, PREFIX_CHARS);
    let suffix = head_chars(prompt.suffix, SUFFIX_CHARS);
    let mut p = String::with_capacity(notes.len() + prefix.len() + suffix.len() + 64);
    p.push_str("<|fim_prefix|>");
    p.push_str(notes);
    p.push_str(prefix);
    p.push_str("<|fim_suffix|>");
    p.push_str(suffix);
    p.push_str("<|fim_middle|>");
    p
}

/// The address the request goes to: `endpoint` with `/completions` appended (a trailing `/` is dropped first), unless
/// it already ends with `/completions`.
pub fn url(endpoint: &str) -> String {
    format!("{}/completions", base_url(endpoint))
}

/// The address of the chat request: the same base, with `/chat/completions` (the shape nearly every server answers,
/// and the one hosted APIs keep).
pub fn chat_url(endpoint: &str) -> String {
    format!("{}/chat/completions", base_url(endpoint))
}

/// The endpoint without its `/completions` tail (the base everything else hangs off).
fn base_url(endpoint: &str) -> String {
    let base = endpoint.trim_end_matches('/');
    if base.ends_with("/completions") {
        base.strip_suffix("/completions").unwrap_or(base).to_string()
    } else {
        base.to_string()
    }
}

/// The JSON body of the request.
pub fn body(query: &Query) -> String {
    serde_json::json!({
        "model": query.model,
        "prompt": query.prompt,
        "max_tokens": MAX_TOKENS,
        "temperature": TEMPERATURE,
        "stream": false,
        "stop": END_MARKS,
    })
    .to_string()
}

/// One chat request: the whole conversation, from the system message to the last ask.
#[derive(Clone, Debug, PartialEq)]
pub struct ChatQuery {
    /// The base address, e.g. [`DEFAULT_ENDPOINT`]; `/chat/completions` is appended.
    pub endpoint: String,
    /// Access token for servers that ask for one; empty = no header.
    pub api_key: String,
    /// The name of the model the server completes with.
    pub model: String,
    /// (role, content) pairs, `"system"` first, then the conversation in order.
    pub messages: Vec<(String, String)>,
}

impl ChatQuery {
    /// A two-message request: the system message and the ask.
    pub fn of_two(endpoint: String, api_key: String, model: String, system: String, user: String) -> ChatQuery {
        ChatQuery { endpoint, api_key, model, messages: vec![("system".into(), system), ("user".into(), user)] }
    }
}

/// The system message of a chat request: an instruct model that is told firmly what its job is stops explaining and
/// starts completing (a raw filled-in-the-middle prompt with such a model often turns into a chat answer).
pub const CHAT_SYSTEM: &str = "You are a code completion engine inside an editor. Predict the code that continues at the <CURSOR> marker. Reply with ONLY the code to insert at the marker: no explanations, no markdown, no code fences, and do not repeat code that is already written. Match the language, the indentation and the style of the surrounding code. Stop when the inserted code is complete.";

/// The system message of the chat panel: a normal assistant, not a completion engine (its answers keep the markdown
/// they come with).
pub const ASSISTANT_SYSTEM: &str = "You are a helpful coding assistant inside the Light IDE. Answer briefly and to the point, in the language the user writes in. Keep code in fenced markdown blocks.";

/// The JSON body of a chat request.
pub fn chat_body(query: &ChatQuery) -> String {
    let messages: Vec<serde_json::Value> = query
        .messages
        .iter()
        .map(|(role, content)| serde_json::json!({"role": role, "content": content}))
        .collect();
    serde_json::json!({
        "model": query.model,
        "messages": messages,
        "max_tokens": MAX_TOKENS,
        "temperature": TEMPERATURE,
        "stream": false,
    })
    .to_string()
}

/// The user message of a chat request: the signatures, then the code with the caret marked `<CURSOR>` (cut to the
/// same limits as the filled-in-the-middle prompt), and the ask. No placeholders anywhere: a model repeats whatever
/// odd token it is shown, so the message only ever contains real code and the marker.
pub fn chat_user(notes: &str, prefix: &str, suffix: &str) -> String {
    let notes = head_chars(notes, NOTES_CHARS);
    let prefix = tail_chars(prefix, PREFIX_CHARS);
    let suffix = head_chars(suffix, SUFFIX_CHARS);
    let mut m = String::with_capacity(notes.len() + prefix.len() + suffix.len() + 96);
    if !notes.is_empty() {
        m.push_str("Definitions from the project:\n");
        m.push_str(notes.trim_end());
        m.push_str("\n\n");
    }
    m.push_str("Code (the caret is marked with <CURSOR>):\n");
    m.push_str(prefix);
    m.push_str("<CURSOR>");
    m.push_str(suffix);
    m.push_str("\n\nWrite only the code to insert at the <CURSOR> marker.");
    m
}

/// The completion of a chat answer: `{"choices": [{"message": {"content": "..."}}]}`.
pub fn parse_json_chat(body: &str) -> Result<String, String> {
    let v: serde_json::Value = serde_json::from_str(body).map_err(|_| "the answer is not JSON".to_string())?;
    if let Some(e) = v.get("error") {
        let msg = e.get("message").and_then(|m| m.as_str()).unwrap_or("unknown error");
        return Err(format!("the server reported an error: {msg}"));
    }
    let text = v
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(|t| t.as_str())
        .ok_or("the answer has no completion")?;
    Ok(clean_chat(text))
}

/// The code out of a chat answer. Models like to wrap the code in markdown fences (or to answer in prose with a
/// fenced block inside): the first fenced block is taken whole, a plain answer is kept as it came. A line that
/// carries the `<CURSOR>` marker never lands in the text, whatever the model echoed back.
pub fn clean_chat(text: &str) -> String {
    // a fenced block is verbatim code: its indentation is kept; a plain answer loses the echoed indent (a leading
    // newline stays: the insertion may begin on the next line)
    let (text, fenced) = if let Some(i) = text.find("```") {
        let rest = &text[i + 3..];
        // the language token the fence may name is skipped with its line
        let rest = match rest.find('\n') {
            Some(j) => &rest[j + 1..],
            None => rest,
        };
        (match rest.rfind("```") {
            Some(e) => &rest[..e],
            None => rest,
        }, true)
    } else {
        (text, false)
    };
    let text = text.lines().filter(|l| !l.contains("<CURSOR>")).collect::<Vec<_>>().join("\n");
    if fenced {
        text.trim_end().to_string()
    } else {
        text.trim_start_matches([' ', '\t']).trim_end().to_string()
    }
}

/// Remove the lines of the answer that merely repeat the tail of the text before the caret (models like to echo the
/// last lines in the order they are written before continuing). The longest tail of up to four lines that the answer
/// starts with goes away, empty lines in front of it with it.
pub fn strip_overlap(prefix: &str, text: &str) -> String {
    let prefix_lines: Vec<&str> = prefix.lines().map(|l| l.trim()).filter(|l| !l.is_empty()).collect();
    let out: Vec<&str> = text.lines().collect();
    let filled: Vec<usize> = (0..out.len()).filter(|&i| !out[i].trim().is_empty()).collect();
    let mut strip = 0usize;
    for k in (1..=4.min(prefix_lines.len()).min(filled.len())).rev() {
        let start = prefix_lines.len() - k;
        if (0..k).all(|i| prefix_lines[start + i] == out[filled[i]].trim()) {
            strip = k;
            break;
        }
    }
    let cut = if strip > 0 { filled[strip - 1] + 1 } else { 0 };
    out[cut.min(out.len())..].join("\n")
}

/// The arguments of the `curl` that sends to `url` (waiting at most `timeout` seconds); the body is read from
/// `body_path`, and what `curl` prints is the response's body followed by a [`MARK`] line with the HTTP status.
pub fn curl_args(url: &str, body_path: &Path, api_key: &str, timeout: u64) -> Vec<String> {
    let mut args: Vec<String> = vec!["-sS".into(), "--max-time".into(), timeout.to_string(), "-X".into(), "POST".into()];
    args.extend(["-H".to_string(), "Content-Type: application/json".into()]);
    if !api_key.is_empty() {
        args.extend(["-H".to_string(), format!("Authorization: Bearer {api_key}")]);
    }
    args.extend(["--data-binary".to_string(), format!("@{}", body_path.display())]);
    args.push("--write-out".into());
    args.push(format!("\n{MARK} %{{http_code}}\n"));
    args.extend(["--url".to_string(), url.to_string()]);
    args
}

/// Send a request and return what the server answered: runs `curl` on the calling thread, so call it from a worker.
/// Hidden: a request comes after every pause in typing, and a console flashing with each one would drive anyone mad.
fn send(url: &str, body_json: &str, api_key: &str, timeout: u64, read: impl Fn(&str) -> Result<String, String>) -> Result<String, String> {
    let dir = std::env::temp_dir();
    let path: PathBuf = dir.join(format!("light-ai-{}-{}.json", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
    let result = (|| {
        std::fs::write(&path, body_json).map_err(|e| format!("the request body was not written: {e}"))?;
        let mut cmd = std::process::Command::new("curl");
        cmd.args(curl_args(url, &path, api_key, timeout));
        no_window(&mut cmd);
        let out = cmd.output().map_err(|e| {
            let hint = if e.kind() == std::io::ErrorKind::NotFound { " (curl not found)" } else { "" };
            format!("curl could not start{hint}: {e}")
        })?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(if err.trim().is_empty() { format!("curl exited with {}", out.status) } else { err.trim().to_string() });
        }
        let output = String::from_utf8_lossy(&out.stdout);
        let output = output.replace("\r\n", "\n");
        let Some(mark) = output.rfind(MARK) else {
            return Err("curl printed no status".into());
        };
        let status: u16 = output[mark + MARK.len()..].split_whitespace().next().unwrap_or("0").parse().unwrap_or(0);
        let rest = output[..mark].strip_suffix('\n').unwrap_or(&output[..mark]);
        if !(200..300).contains(&status) {
            let why = serde_json::from_str::<serde_json::Value>(rest)
                .ok()
                .and_then(|v| Some(v.get("error")?.get("message")?.as_str()?.to_string()))
                .unwrap_or_else(|| rest.chars().take(200).collect());
            return Err(format!("the server answered {status}: {why}"));
        }
        read(rest)
    })();
    let _ = std::fs::remove_file(&path);
    result
}

/// Send the filled-in-the-middle query and return the completion.
pub fn run(query: &Query) -> Result<String, String> {
    send(&url(&query.endpoint), &body(query), &query.api_key, TIMEOUT_SECS, parse_json)
}

/// Send the chat query and return the answer. A conversation is waited for much longer than a suggestion: a small
/// local model writes its answer for a while.
pub fn run_chat(query: &ChatQuery) -> Result<String, String> {
    send(&chat_url(&query.endpoint), &chat_body(query), &query.api_key, CHAT_TIMEOUT_SECS, |rest| parse_json_chat(rest).map(|t| clean_chat(&t)))
}

/// Send a chat query and return the answer as it came (no code extraction): the chat panel shows the model's
/// markdown as it is.
pub fn run_chat_raw(query: &ChatQuery) -> Result<String, String> {
    send(&chat_url(&query.endpoint), &chat_body(query), &query.api_key, CHAT_TIMEOUT_SECS, parse_json_chat)
}

/// Keep a helper process off the screen: a console would flash for every request (and every unpacking).
fn no_window(cmd: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

/// Split what `curl` printed into the status and the body and read the completion out of the body.
pub fn parse_output(output: &str) -> Result<String, String> {
    let output = output.replace("\r\n", "\n");
    let Some(mark) = output.rfind(MARK) else {
        return Err("curl printed no status".into());
    };
    let status: u16 = output[mark + MARK.len()..].split_whitespace().next().unwrap_or("0").parse().unwrap_or(0);
    let rest = output[..mark].strip_suffix('\n').unwrap_or(&output[..mark]);
    if !(200..300).contains(&status) {
        let why = serde_json::from_str::<serde_json::Value>(rest)
            .ok()
            .and_then(|v| Some(v.get("error")?.get("message")?.as_str()?.to_string()))
            .unwrap_or_else(|| rest.chars().take(200).collect());
        return Err(format!("the server answered {status}: {why}"));
    }
    parse_json(rest)
}

/// The completion of an answer body: `{"choices": [{"text": "..."}]}`, cut at the model's end mark.
pub fn parse_json(body: &str) -> Result<String, String> {
    let v: serde_json::Value = serde_json::from_str(body).map_err(|_| "the answer is not JSON".to_string())?;
    if let Some(e) = v.get("error") {
        let msg = e.get("message").and_then(|m| m.as_str()).unwrap_or("unknown error");
        return Err(format!("the server reported an error: {msg}"));
    }
    let text = v
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("text"))
        .and_then(|t| t.as_str())
        .ok_or("the answer has no completion")?;
    Ok(clean(text))
}

/// Cut the completion at the first end-of-completion mark, drop the leading indent the model echoed back (a newline
/// stays: the continuation may begin on the next line) and drop the trailing whitespace.
pub fn clean(text: &str) -> String {
    let mut end = text.len();
    for mark in END_MARKS {
        if let Some(i) = text.find(mark) {
            end = end.min(i);
        }
    }
    text[..end].trim_start_matches([' ', '\t']).trim_end().to_string()
}

static SEQ: AtomicU64 = AtomicU64::new(0);

/// The first at most `n` characters of `s`.
fn head_chars(s: &str, n: usize) -> &str {
    match s.char_indices().nth(n) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

/// The last at most `n` characters of `s`, starting after a newline when the cut lands mid-line (a half line at the
/// top of the prompt would confuse the model about the indentation).
fn tail_chars(s: &str, n: usize) -> &str {
    let Some((i, _)) = s.char_indices().nth(s.chars().count().saturating_sub(n)) else {
        return s;
    };
    let cut = &s[i..];
    if s[..i].is_empty() || s[..i].ends_with('\n') {
        return cut;
    }
    match cut.find('\n') {
        Some(j) => &cut[j + 1..],
        None => cut,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_prompt_wraps_the_parts_in_the_fim_order() {
        let p = fim_prompt(&Prompt { notes: "// sigs\n", prefix: "fn add() {\n", suffix: "\n}" });
        assert_eq!(p, "<|fim_prefix|>// sigs\nfn add() {\n<|fim_suffix|>\n}<|fim_middle|>");
    }

    #[test]
    fn a_long_prefix_keeps_its_end_and_starts_at_a_line() {
        let lines: String = (0..3000).map(|i| format!("line {i}\n")).collect();
        let p = fim_prompt(&Prompt { notes: "", prefix: &lines, suffix: "" });
        assert!(p.starts_with("<|fim_prefix|>line "), "a whole line, not a half one");
        assert!(p.contains("line 2999\n<|fim_suffix|>"), "the end nearest the caret is kept");
        assert!(p.len() < PREFIX_CHARS * 4 + 64);
    }

    #[test]
    fn a_short_text_is_not_cut() {
        let p = fim_prompt(&Prompt { notes: "", prefix: "abc", suffix: "def" });
        assert!(p.contains("abcdef") || p.contains("abc<|fim_suffix|>def"));
    }

    #[test]
    fn the_url_gets_completions_appended_once() {
        assert_eq!(url("http://localhost:11434/v1"), "http://localhost:11434/v1/completions");
        assert_eq!(url("http://localhost:11434/v1/"), "http://localhost:11434/v1/completions");
        assert_eq!(url("http://localhost:11434/v1/completions"), "http://localhost:11434/v1/completions");
        assert_eq!(chat_url("http://localhost:11434/v1"), "http://localhost:11434/v1/chat/completions");
        assert_eq!(chat_url("http://localhost:11434/v1/completions"), "http://localhost:11434/v1/chat/completions");
    }

    #[test]
    fn the_chat_body_carries_the_system_and_the_user_messages() {
        let q = ChatQuery::of_two("http://x/v1".into(), String::new(), "m".into(), "s".into(), "u".into());
        let v: serde_json::Value = serde_json::from_str(&chat_body(&q)).unwrap();
        assert_eq!(v["model"], "m");
        assert_eq!(v["messages"][0]["role"], "system");
        assert_eq!(v["messages"][0]["content"], "s");
        assert_eq!(v["messages"][1]["role"], "user");
        assert_eq!(v["messages"][1]["content"], "u");
        assert_eq!(v["max_tokens"], MAX_TOKENS);
    }

    #[test]
    fn a_chat_answer_is_read_out_of_the_message() {
        let out = "{\"choices\":[{\"message\":{\"role\":\"assistant\",\"content\":\"    return 42\"}}]}\n\n@@light-ai@@ 200\n";
        assert_eq!(parse_output(out).unwrap_err(), "the answer has no completion", "the completions reader does not fit a chat answer");
        assert_eq!(parse_json_chat("{\"choices\":[{\"message\":{\"content\":\"  x  \"}}]}").unwrap(), "x");
    }

    #[test]
    fn the_code_is_taken_out_of_markdown_fences() {
        assert_eq!(clean_chat("```python\n    return 42\n```"), "    return 42");
        assert_eq!(clean_chat("Here is the fix:\n```py\ncode\n```"), "code");
        assert_eq!(clean_chat("```python\ncode"), "code", "an answer cut in the middle still gives its code");
        assert_eq!(clean_chat("plain\nlines"), "plain\nlines");
        assert_eq!(clean_chat("\n    body;\n"), "\n    body;", "a leading newline stays, the echoed indent goes");
        assert_eq!(clean_chat("(nothing)\n<CURSOR>"), "(nothing)", "the marker line never lands in the text");
        assert_eq!(clean_chat("```py\n<CURSOR>\n```"), "", "a marker line inside a fence goes too");
    }

    #[test]
    fn the_chat_user_message_marks_the_caret_and_never_placesholders() {
        let m = chat_user("// sig\n", "before\n", "after");
        assert!(m.starts_with("Definitions from the project:\n// sig\n\nCode (the caret is marked with <CURSOR>):\nbefore\n<CURSOR>after\n\nWrite only the code to insert at the <CURSOR> marker."), "{m}");
        let m = chat_user("", "before\n", "");
        assert!(!m.contains("Definitions from the project"), "no notes, no section");
        assert!(m.contains("before\n<CURSOR>\n\nWrite only the code"), "no placeholder for an empty suffix: {m}");
    }

    #[test]
    fn the_echoed_tail_of_the_prefix_is_cut_from_the_answer() {
        let prefix = "import math\n\ndef mul(a, b):\n";
        assert_eq!(strip_overlap(prefix, "    return a * b"), "    return a * b");
        assert_eq!(strip_overlap(prefix, "def mul(a, b):\n    return a * b"), "    return a * b");
        assert_eq!(strip_overlap(prefix, "\ndef mul(a, b):\n    return a * b"), "    return a * b");
        let longer = "def a():\n    pass\n\ndef b():\n";
        assert_eq!(strip_overlap(longer, "def a():\n    pass\n\ndef b():\n    return 1"), "    return 1");
    }

    #[test]
    fn the_body_carries_the_model_the_prompt_and_the_stops() {
        let q = Query { endpoint: "http://x/v1".into(), api_key: String::new(), model: "m".into(), prompt: "p".into() };
        let v: serde_json::Value = serde_json::from_str(&body(&q)).unwrap();
        assert_eq!(v["model"], "m");
        assert_eq!(v["prompt"], "p");
        assert_eq!(v["max_tokens"], MAX_TOKENS);
        assert_eq!(v["stream"], false);
        assert!(v["stop"].as_array().unwrap().iter().any(|s| s == "<|fim_end|>"));
    }

    #[test]
    fn the_curl_arguments_post_the_body_and_name_the_url() {
        let a = curl_args("http://x/v1/completions", Path::new("/tmp/b.json"), "k", TIMEOUT_SECS);
        assert!(a.windows(2).any(|pair| pair[0] == "--max-time" && pair[1] == TIMEOUT_SECS.to_string()));
        assert!(a.contains(&"POST".to_string()));
        assert!(a.iter().any(|s| s == "Authorization: Bearer k"));
        assert!(a.iter().any(|s| s.contains(MARK)));
        assert!(a.iter().any(|s| s.contains("/tmp/b.json")));
        assert!(a.last().unwrap().starts_with("http://x/v1/completions"));
        let a = curl_args("http://x/v1/completions", Path::new("/tmp/b.json"), "", TIMEOUT_SECS);
        assert!(!a.iter().any(|s| s.contains("Authorization")));
    }

    #[test]
    fn an_answer_is_read_and_cut_at_the_end_mark() {
        let out = "{\"choices\":[{\"text\":\"    return 42<|fim_end|> more\"}]}\n\n@@light-ai@@ 200\n";
        assert_eq!(parse_output(out).unwrap(), "return 42");
        assert_eq!(parse_json(r#"{"choices":[{"text":"  x  "}]}"#).unwrap(), "x");
    }

    #[test]
    fn an_error_status_carries_the_server_message() {
        let out = "{\"error\":{\"message\":\"model not found\"}}\n\n@@light-ai@@ 404\n";
        let e = parse_output(out).unwrap_err();
        assert!(e.contains("404") && e.contains("model not found"), "{e}");
    }

    #[test]
    fn a_json_error_in_a_200_answer_is_an_error() {
        let e = parse_json(r#"{"error":{"message":"bad model"}}"#).unwrap_err();
        assert!(e.contains("bad model"));
        assert!(parse_json("not json").unwrap_err().contains("not JSON"));
        assert!(parse_json(r#"{"choices":[]}"#).unwrap_err().contains("no completion"));
    }

    #[test]
    fn clean_stops_at_any_end_mark_and_trims_the_tail() {
        assert_eq!(clean("abc<|endoftext|>"), "abc");
        assert_eq!(clean("abc<|file_sep|>x"), "abc");
        assert_eq!(clean("  abc \n\n"), "abc");
        assert_eq!(clean("\n    body;\n"), "\n    body;");
    }

    /// A local server that answers one request with `status` and `answer` and hands back what was asked.
    fn fake_server(status: &'static str, answer: &'static str) -> (String, std::thread::JoinHandle<String>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = vec![0u8; 65536];
            let mut got = Vec::new();
            loop {
                let n = s.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                got.extend_from_slice(&buf[..n]);
                if let Ok(t) = std::str::from_utf8(&got)
                    && let Some(i) = t.find("\r\n\r\n")
                {
                    let len: usize = t.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap_or(0))).unwrap_or(0);
                    if got.len() >= i + 4 + len {
                        break;
                    }
                }
            }
            let head = String::from_utf8_lossy(&got).to_string();
            let reply = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{answer}", answer.len());
            let _ = s.write_all(reply.as_bytes());
            let _ = s.flush();
            head
        });
        (format!("http://{addr}/v1"), handle)
    }

    #[test]
    fn a_real_roundtrip_against_a_local_server() {
        let (endpoint, handle) = fake_server("200 OK", r#"{"choices":[{"text":"ok-knight"}]}"#);
        let q = Query { endpoint, api_key: "test-key".into(), model: "m".into(), prompt: "p".into() };
        assert_eq!(run(&q).unwrap(), "ok-knight");
        let head = handle.join().unwrap();
        assert!(head.starts_with("POST /v1/completions"), "{head}");
        assert!(head.contains("Authorization: Bearer test-key"), "{head}");
        assert!(head.contains("\"prompt\":\"p\""), "{head}");
    }

    #[test]
    fn an_error_answer_from_a_local_server_is_an_error() {
        let (endpoint, handle) = fake_server("401 Unauthorized", r#"{"error":{"message":"bad key"}}"#);
        let q = Query { endpoint, api_key: String::new(), model: "m".into(), prompt: "p".into() };
        let e = run(&q).unwrap_err();
        assert!(e.contains("401") && e.contains("bad key"), "{e}");
        handle.join().unwrap();
    }
}
