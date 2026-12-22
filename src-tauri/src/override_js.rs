//! Run untrusted transformations in a fresh, unprivileged copy of this executable.
//! QuickJS gets JSON and ECMAScript builtins only. No loader, host callbacks,
//! browser, Tauri, environment, filesystem or networking bindings are installed.
use serde_json::Value;
use std::{
    io::Read,
    time::{Duration, Instant},
};
#[cfg(not(test))]
use std::{
    io::Write,
    process::{Command, Stdio},
};

const LIMIT: usize = 16 * 1024 * 1024;
pub const ARG: &str = "--evaluate-profile";

fn evaluate(source: &str, profile: &Value) -> Result<Value, String> {
    let runtime = rquickjs::Runtime::new().map_err(|e| e.to_string())?;
    runtime.set_memory_limit(96 * 1024 * 1024);
    runtime.set_max_stack_size(512 * 1024);
    let start = Instant::now();
    runtime.set_interrupt_handler(Some(Box::new(move || {
        start.elapsed() > Duration::from_secs(1)
    })));
    let ctx = rquickjs::Context::full(&runtime).map_err(|e| e.to_string())?;
    let input = serde_json::to_string(&profile.to_string()).map_err(|e| e.to_string())?;
    let code = format!(
        r#"
        const noop = () => {{}};
        const console = Object.freeze({{log:noop, info:noop, warn:noop, error:noop, debug:noop}});
        const inputProfile = JSON.parse({input});
        {source}
        ;(() => {{
            const output = main(inputProfile);
            if (!output || typeof output !== 'object' || Array.isArray(output) || typeof output.then === 'function')
                throw Error('Expected a synchronous object');
            return JSON.stringify(output);
        }})()
    "#
    );
    let result = ctx
        .with(|ctx| ctx.eval::<String, _>(code))
        .map_err(|_| "JavaScript override failed or exceeded its limits")?;
    decode(result.as_bytes())
}

fn decode(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() > LIMIT {
        return Err("Override exceeds 16 MiB".into());
    }
    let profile: Value = serde_json::from_slice(bytes).map_err(|_| "Invalid override output")?;
    if !profile.is_object() {
        return Err("Expected an object from main(profile)".into());
    }
    Ok(profile)
}

pub fn worker() -> Result<(), String> {
    let (source, profile): (String, Value) =
        serde_json::from_reader(std::io::stdin().take((LIMIT + 1) as u64))
            .map_err(|_| "Invalid override input")?;
    let result = evaluate(&source, &profile)?;
    serde_json::to_writer(std::io::stdout(), &result).map_err(|e| e.to_string())
}

#[cfg(not(test))]
pub fn run(source: &str, profile: &Value) -> Result<Value, String> {
    let input = serde_json::to_vec(&(source, profile)).map_err(|e| e.to_string())?;
    if input.len() > LIMIT {
        return Err("Override input exceeds 16 MiB".into());
    }
    let mut child = Command::new(std::env::current_exe().map_err(|e| e.to_string())?)
        .arg(ARG)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let start = Instant::now();
    std::thread::scope(|scope| {
        // Drain both pipes concurrently so a large document cannot block the deadline.
        let writer = scope.spawn(move || stdin.write_all(&input));
        let reader = scope.spawn(move || {
            let mut bytes = Vec::new();
            stdout.take((LIMIT + 1) as u64).read_to_end(&mut bytes)?;
            Ok::<_, std::io::Error>(bytes)
        });
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success()=>break,
                Ok(Some(_)) => return Err("JavaScript override failed. Check main(profile), execution time and output size.".into()),
                Ok(None) if start.elapsed()<Duration::from_secs(3)=>std::thread::sleep(Duration::from_millis(10)),
                _=>{
                    let _=child.kill();
                    let _=child.wait();
                    return Err("JavaScript worker timed out or failed".into());
                }
            }
        }
        writer
            .join()
            .map_err(|_| "Override writer failed")?
            .map_err(|e| e.to_string())?;
        let bytes = reader
            .join()
            .map_err(|_| "Override reader failed")?
            .map_err(|e| e.to_string())?;
        decode(&bytes)
    })
}

#[cfg(test)]
pub fn run(source: &str, profile: &Value) -> Result<Value, String> {
    evaluate(source, profile)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn js_has_no_host_bindings_and_requires_an_object() {
        let result=run("function main(p){ p.rules.push(typeof fetch,typeof process, typeof require, typeof __TAURI__);return p }",&json!({"rules":[]})).unwrap();
        assert_eq!(
            result["rules"],
            json!(["undefined", "undefined", "undefined", "undefined"])
        );
        for script in [
            "function main(){return []}",
            "async function main(p){return p}",
            "throw Error('stop')",
        ] {
            assert!(run(script, &json!({})).is_err());
        }
    }
    #[test]
    fn interrupts_unbounded_script() {
        assert!(run("function main(){while(true){}}", &json!({})).is_err());
    }
}
