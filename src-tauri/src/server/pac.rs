use axum::{
    extract::State,
    http::{header, HeaderValue},
    response::IntoResponse,
    routing::get,
    Router,
};
use std::{net::SocketAddr, sync::Arc};
use tokio::{
    net::TcpListener,
    sync::{oneshot, Mutex, RwLock},
    task::JoinHandle,
    time::{timeout, Duration},
};

const PAC_CONTENT_TYPE: &str = "application/x-ns-proxy-autoconfig";
const PAC_STOP_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone)]
struct PacRouteState {
    script: Arc<RwLock<String>>,
}

struct RunningPacServer {
    port: u16,
    shutdown: oneshot::Sender<()>,
    task: JoinHandle<()>,
    script: Arc<RwLock<String>>,
}

#[derive(Default)]
pub struct PacServer {
    inner: Mutex<Option<RunningPacServer>>,
}

impl PacServer {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn start_or_update(&self, script: &str, mixed_port: u16) -> Result<u16, String> {
        let rendered = render_script(script, mixed_port)?;
        let mut inner = self.inner.lock().await;
        if let Some(server) = inner.as_mut() {
            *server.script.write().await = rendered;
            return Ok(server.port);
        }

        let script = Arc::new(RwLock::new(rendered));
        let app = Router::new()
            .route("/pac", get(get_pac_script))
            .with_state(PacRouteState {
                script: Arc::clone(&script),
            });
        let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .map_err(|error| format!("failed to bind loopback PAC server: {error}"))?;
        let port = listener
            .local_addr()
            .map_err(|error| format!("failed to read PAC server address: {error}"))?
            .port();
        let (shutdown, shutdown_rx) = oneshot::channel();
        let task = tokio::spawn(async move {
            let server = axum::serve(listener, app).with_graceful_shutdown(async move {
                let _ = shutdown_rx.await;
            });
            if let Err(error) = server.await {
                log::error!("PAC server failed: {error}");
            }
        });
        *inner = Some(RunningPacServer {
            port,
            shutdown,
            task,
            script,
        });
        Ok(port)
    }

    pub async fn update_script(&self, script: &str, mixed_port: u16) -> Result<(), String> {
        let rendered = render_script(script, mixed_port)?;
        let inner = self.inner.lock().await;
        let server = inner
            .as_ref()
            .ok_or_else(|| "PAC server is not running".to_string())?;
        *server.script.write().await = rendered;
        Ok(())
    }

    pub async fn port(&self) -> Option<u16> {
        self.inner.lock().await.as_ref().map(|server| server.port)
    }

    pub async fn stop(&self) {
        let server = self.inner.lock().await.take();
        if let Some(server) = server {
            let _ = server.shutdown.send(());
            if await_task_or_abort(server.task, PAC_STOP_TIMEOUT).await {
                log::warn!("PAC server graceful shutdown timed out; task was aborted");
            }
        }
    }
}

async fn await_task_or_abort(mut task: JoinHandle<()>, duration: Duration) -> bool {
    match timeout(duration, &mut task).await {
        Ok(_) => false,
        Err(_) => {
            task.abort();
            let _ = task.await;
            true
        }
    }
}

fn render_script(script: &str, mixed_port: u16) -> Result<String, String> {
    validate_pac_script(script)?;
    if mixed_port == 0 {
        return Err("PAC script requires a non-zero mixed port".into());
    }
    Ok(script.replace("%mixed-port%", &mixed_port.to_string()))
}

pub(crate) fn validate_pac_script(script: &str) -> Result<(), String> {
    if script.trim().is_empty() {
        return Err("PAC script must not be empty".into());
    }
    if script.contains('\0') {
        return Err("PAC script must not contain NUL bytes".into());
    }
    let code = pac_code_tokens(script);
    if has_pac_function_declaration(&code) {
        #[cfg(windows)]
        validate_windows_syntax(script)?;
        Ok(())
    } else {
        Err(
            "PAC script failed conservative PAC validation: expected a `function FindProxyForURL(...) { ... }` declaration with valid identifier parameters"
                .into(),
        )
    }
}

#[cfg(windows)]
fn validate_windows_syntax(script: &str) -> Result<(), String> {
    // Function compiles its argument as a body. Never invoke the resulting
    // function or evaluate user-provided PAC source as a script.
    let runtime = rquickjs::Runtime::new().map_err(|e| e.to_string())?;
    runtime.set_memory_limit(16 * 1024 * 1024);
    runtime.set_max_stack_size(256 * 1024);
    let context = rquickjs::Context::full(&runtime).map_err(|e| e.to_string())?;
    let rendered = script.replace("%mixed-port%", "7890");
    context.with(|ctx| {
        let compile: rquickjs::Function = ctx
            .globals()
            .get("Function")
            .map_err(|e: rquickjs::Error| e.to_string())?;
        compile
            .call::<_, rquickjs::Function>((rendered,))
            .map(|_| ())
            .map_err(|_| "Invalid JavaScript syntax in PAC script".to_string())
    })
}

#[derive(Clone, Copy)]
enum ScriptLexState {
    Code,
    SingleQuoted,
    DoubleQuoted,
    Template,
    LineComment,
    BlockComment,
}

fn pac_code_tokens(script: &str) -> String {
    let mut output = String::with_capacity(script.len());
    let mut characters = script.chars().peekable();
    let mut state = ScriptLexState::Code;
    while let Some(character) = characters.next() {
        match state {
            ScriptLexState::Code => match character {
                '\'' => {
                    output.push(' ');
                    state = ScriptLexState::SingleQuoted;
                }
                '"' => {
                    output.push(' ');
                    state = ScriptLexState::DoubleQuoted;
                }
                '`' => {
                    output.push(' ');
                    state = ScriptLexState::Template;
                }
                '/' if characters.peek() == Some(&'/') => {
                    output.push_str("  ");
                    characters.next();
                    state = ScriptLexState::LineComment;
                }
                '/' if characters.peek() == Some(&'*') => {
                    output.push_str("  ");
                    characters.next();
                    state = ScriptLexState::BlockComment;
                }
                _ => output.push(character),
            },
            ScriptLexState::SingleQuoted
            | ScriptLexState::DoubleQuoted
            | ScriptLexState::Template => {
                let quote = match state {
                    ScriptLexState::SingleQuoted => '\'',
                    ScriptLexState::DoubleQuoted => '"',
                    ScriptLexState::Template => '`',
                    _ => unreachable!(),
                };
                push_masked(&mut output, character);
                if character == '\\' {
                    if let Some(escaped) = characters.next() {
                        push_masked(&mut output, escaped);
                    }
                } else if character == quote {
                    state = ScriptLexState::Code;
                }
            }
            ScriptLexState::LineComment => {
                push_masked(&mut output, character);
                if character == '\n' || character == '\r' {
                    state = ScriptLexState::Code;
                }
            }
            ScriptLexState::BlockComment => {
                push_masked(&mut output, character);
                if character == '*' && characters.peek() == Some(&'/') {
                    output.push(' ');
                    characters.next();
                    state = ScriptLexState::Code;
                }
            }
        }
    }
    output
}

fn push_masked(output: &mut String, character: char) {
    if character == '\n' || character == '\r' {
        output.push(character);
    } else {
        output.push(' ');
    }
}
fn has_pac_function_declaration(script: &str) -> bool {
    const FUNCTION: &str = "function";
    const PAC_FUNCTION: &str = "FindProxyForURL";
    let mut offset = 0;
    while let Some(relative_start) = script[offset..].find(FUNCTION) {
        let start = offset + relative_start;
        let before = script[..start].chars().next_back();
        let after_function = start + FUNCTION.len();
        let after = script[after_function..].chars().next();
        if before.is_some_and(is_identifier_character) || after.is_some_and(is_identifier_character)
        {
            offset = after_function;
            continue;
        }

        let rest = script[after_function..].trim_start();
        let Some(rest) = rest.strip_prefix(PAC_FUNCTION) else {
            offset = after_function;
            continue;
        };
        if rest.chars().next().is_some_and(is_identifier_character) {
            offset = after_function;
            continue;
        }
        let rest = rest.trim_start();
        let Some(rest) = rest.strip_prefix('(') else {
            offset = after_function;
            continue;
        };
        let Some(close_parenthesis) = rest.find(')') else {
            return false;
        };
        let parameters = rest[..close_parenthesis].trim();
        let valid_parameters = parameters.is_empty()
            || parameters
                .split(',')
                .all(|parameter| is_identifier(parameter.trim()));
        let body = rest[close_parenthesis + 1..].trim_start();
        if valid_parameters
            && body
                .strip_prefix('{')
                .is_some_and(|body| body.contains('}'))
        {
            return true;
        }
        offset = after_function;
    }
    false
}

fn is_identifier(value: &str) -> bool {
    let mut characters = value.chars();
    characters.next().is_some_and(|character| {
        character.is_ascii_alphabetic() || character == '_' || character == '$'
    }) && characters.all(is_identifier_character)
}

fn is_identifier_character(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_' || character == '$'
}

async fn get_pac_script(State(state): State<PacRouteState>) -> impl IntoResponse {
    let body = state.script.read().await.clone();
    (
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static(PAC_CONTENT_TYPE),
            ),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("no-store, no-cache, must-revalidate"),
            ),
            (header::PRAGMA, HeaderValue::from_static("no-cache")),
            (header::EXPIRES, HeaderValue::from_static("0")),
        ],
        body,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn serves_configured_script_on_loopback_without_caching() {
        let server = PacServer::new();
        let port = server
            .start_or_update(
                "function FindProxyForURL(url, host) { return 'PROXY 127.0.0.1:%mixed-port%'; }",
                7890,
            )
            .await
            .unwrap();

        let response = reqwest::get(format!("http://127.0.0.1:{port}/pac"))
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        assert_eq!(response.headers()["content-type"], PAC_CONTENT_TYPE);
        assert_eq!(
            response.headers()["cache-control"],
            "no-store, no-cache, must-revalidate"
        );
        assert_eq!(response.headers()["pragma"], "no-cache");
        assert_eq!(
            response.text().await.unwrap(),
            "function FindProxyForURL(url, host) { return 'PROXY 127.0.0.1:7890'; }"
        );
        server.stop().await;
    }

    #[tokio::test]
    async fn updates_script_in_place_and_restarts_on_a_new_dynamic_port_after_stop() {
        let server = PacServer::new();
        let first_port = server
            .start_or_update(
                "function FindProxyForURL(url, host) { return '%mixed-port%'; }",
                7890,
            )
            .await
            .unwrap();
        let same_port = server
            .start_or_update(
                "function FindProxyForURL(url, host) { return '%mixed-port%'; }",
                7891,
            )
            .await
            .unwrap();
        assert_eq!(first_port, same_port);
        let body = reqwest::get(format!("http://127.0.0.1:{first_port}/pac"))
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(body.contains("7891"));

        server.stop().await;
        assert_eq!(server.port().await, None);
        let next_port = server
            .start_or_update(
                "function FindProxyForURL(url, host) { return 'DIRECT'; }",
                7891,
            )
            .await
            .unwrap();
        assert_ne!(next_port, 0);
        server.stop().await;
    }

    #[tokio::test]
    async fn rejects_empty_script_and_zero_port_without_binding() {
        let server = PacServer::new();
        assert!(server.start_or_update("  ", 7890).await.is_err());
        assert!(server
            .start_or_update("function FindProxyForURL(url, host) {}", 0,)
            .await
            .is_err());
        assert_eq!(server.port().await, None);
    }

    #[test]
    fn accepts_zero_or_multiple_valid_function_parameters() {
        for script in [
            "function FindProxyForURL() { return 'DIRECT'; }",
            "function FindProxyForURL(url, host, context) { return 'DIRECT'; }",
        ] {
            assert_eq!(render_script(script, 7890).unwrap(), script);
        }
    }

    #[test]
    fn rejects_scripts_without_a_valid_pac_function_declaration() {
        for script in [
            "not a PAC script",
            "function chooseProxy(url, host) { return 'DIRECT'; }",
            "function FindProxyForURL(url,) { return 'DIRECT'; }",
            "function FindProxyForURL(url, host) return 'DIRECT';",
        ] {
            let error = render_script(script, 7890).unwrap_err();
            assert!(error.contains("conservative PAC validation"));
        }
    }

    #[test]
    fn rejects_pac_declarations_that_only_appear_in_comments_or_strings() {
        for script in [
            "/* function FindProxyForURL(url, host) { return 'DIRECT'; } */",
            "// function FindProxyForURL(url, host) { return 'DIRECT'; }\nvar mode = 'DIRECT';",
            "'function FindProxyForURL(url, host) { return \\'DIRECT\\'; }'",
            "\"function FindProxyForURL(url, host) { return 'DIRECT'; }\"",
            "`function FindProxyForURL(url, host) { return 'DIRECT'; }`",
        ] {
            let error = render_script(script, 7890).unwrap_err();
            assert!(error.contains("conservative PAC validation"));
        }
    }

    #[test]
    fn accepts_comments_between_pac_function_tokens() {
        let script = r#"
function /* declaration */ FindProxyForURL /* name */ (
  url,
  /* parameter */ host
) {
  return "DIRECT";
}
"#;

        assert_eq!(render_script(script, 7890).unwrap(), script);
    }

    #[test]
    fn rejects_nul_in_pac_script() {
        let error = render_script(
            "function FindProxyForURL(url, host) { return 'DIRECT'; }\0",
            7890,
        )
        .unwrap_err();
        assert!(error.contains("NUL"));
    }

    #[test]
    fn accepts_direct_only_pac_without_mixed_port_placeholder() {
        let script = "function FindProxyForURL(url, host) { return 'DIRECT'; }";
        assert_eq!(render_script(script, 7890).unwrap(), script);
    }

    #[tokio::test]
    async fn timed_out_pac_task_is_aborted_and_dropped() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        };

        struct Dropped(Arc<AtomicBool>);
        impl Drop for Dropped {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        let dropped = Arc::new(AtomicBool::new(false));
        let task_dropped = Arc::clone(&dropped);
        let task = tokio::spawn(async move {
            let _guard = Dropped(task_dropped);
            std::future::pending::<()>().await;
        });

        assert!(await_task_or_abort(task, Duration::from_millis(1)).await);
        assert!(dropped.load(Ordering::SeqCst));
    }
}
