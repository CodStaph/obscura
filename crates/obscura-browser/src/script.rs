//! Declarative automation scripts: one agent tool call runs a whole
//! navigate -> wait -> extract -> click chain inside the browser and returns
//! a structured trace, so the agent pays one round trip per task instead of
//! one per step. The script is data (not arbitrary code): every step maps
//! onto an existing Page primitive, the whole script is statically
//! auditable, and the engine enforces a step cap, a repeat cap and a
//! wall-clock budget.

use crate::lifecycle::WaitUntil;
use crate::page::Page;
use serde_json::{json, Value};
use std::time::Instant;

/// Hard limits so a bad script cannot wedge the session.
const MAX_STEPS: usize = 200;
const MAX_REPEAT: u64 = 50;
const MAX_EXTRACT_BYTES: usize = 256 * 1024;

/// Navigate step: the script aborts when the page cannot load; every later
/// step would run against the wrong document anyway.
async fn step_navigate(page: &mut Page, step: &Value) -> Result<Value, String> {
    let url = step
        .get("url")
        .and_then(Value::as_str)
        .ok_or("navigate step requires url")?;
    let wait_until = step
        .get("waitUntil")
        .and_then(Value::as_str)
        .unwrap_or("contentstable");
    page.navigate_with_wait(url, WaitUntil::from_str(wait_until))
        .await
        .map_err(|error| format!("navigate failed: {error}"))?;
    Ok(json!({
        "url": page.url_string(),
        "title": page.title,
    }))
}

/// Shared action templates. The MCP tools build the same JS, so the strings
/// live here once: a fix to trusted-event dispatch or field-value setting
/// applies to both surfaces instead of drifting between them.
pub fn click_js(selector: &str) -> String {
    format!(
        "(function(){{var el=document.querySelector({sel});\
if(!el)return\"error:element not found\";\
el.click();return\"ok\";}})()",
        sel = serde_json::to_string(selector).unwrap()
    )
}

pub fn fill_js(selector: &str, value: &str) -> String {
    format!(
        "(function(){{var el=document.querySelector({sel});\
if(!el)return\"error:element not found\";\
globalThis.__obscura_setFieldValue(el,\"value\",{val});\
globalThis.__obscura_dispatchDomEvent(el,globalThis.__obscura_markTrusted(new Event(\"input\",{{bubbles:true}})));\
globalThis.__obscura_dispatchDomEvent(el,globalThis.__obscura_markTrusted(new Event(\"change\",{{bubbles:true}})));\
return\"ok\";}})()",
        sel = serde_json::to_string(selector).unwrap(),
        val = serde_json::to_string(value).unwrap()
    )
}

pub fn type_js(selector: &str, text: &str) -> String {
    // Same value+input/change dispatch as fill: the shape MCP's browser_type
    // uses today.
    fill_js(selector, text)
}

pub fn select_option_js(selector: &str, value: &str) -> String {
    format!(
        "(function(){{var el=document.querySelector({sel});\
if(!el)return\"error:element not found\";\
el.value={val};\
globalThis.__obscura_dispatchDomEvent(el,globalThis.__obscura_markTrusted(new Event(\"change\",{{bubbles:true}})));\
return\"ok\";}})()",
        sel = serde_json::to_string(selector).unwrap(),
        val = serde_json::to_string(value).unwrap()
    )
}

pub fn press_key_js(key: &str) -> String {
    format!(
        "(function(){{var el=document.activeElement||document.body;\
el.focus&&el.focus();\
var ev=new KeyboardEvent(\"keydown\",{{bubbles:true,cancelable:true,key:{key}}});\
globalThis.__obscura_markTrusted(ev);\
el.dispatchEvent(ev);\
return\"ok\";}})()",
        key = serde_json::to_string(key).unwrap()
    )
}

pub fn scroll_js(selector: &str) -> String {
    format!(
        "(function(){{var el=document.querySelector({sel});\
if(!el)return\"error:element not found\";\
el.scrollIntoView({{block:\"center\"}});window.scrollTo(0,0);return\"ok\";}})()",
        sel = serde_json::to_string(selector).unwrap()
    )
}

/// One executed step: {i, op, ok, duration_ms, result?, error?}.
fn step_record(i: usize, op: &str, ok: bool, started: Instant, result: Option<Value>, error: Option<String>) -> Value {
    let mut record = json!({
        "i": i,
        "op": op,
        "ok": ok,
        "duration_ms": started.elapsed().as_millis() as u64,
    });
    if let Some(result) = result {
        record["result"] = result;
    }
    if let Some(error) = error {
        record["error"] = Value::String(error);
    }
    record
}

/// JSON truthiness for wait/assert results: booleans, non-zero numbers and
/// non-empty strings pass; null/false/0/empty fail.
fn json_truthy(value: &Value) -> bool {
    match value {
        Value::Bool(true) => true,
        Value::Number(number) => number.as_f64().map(|n| n != 0.0).unwrap_or(false),
        Value::String(text) => !text.is_empty(),
        _ => false,
    }
}

/// Execute one step. Returns (record, stop): `stop` says whether the whole
/// script must abort after this step (a failed navigation, or an
/// abort_on_fail assert); every other failure is recorded and the script
/// keeps extracting what it can so the agent diagnoses from a full trace.
async fn execute_step(
    page: &mut Page,
    step: &Value,
    seq: usize,
    budget_ms: u64,
    script_started: Instant,
) -> (Value, bool) {
    let op = step.get("op").and_then(Value::as_str).unwrap_or("?");
    let started = Instant::now();
    let (ok, result, error, stop) = match op {
        "navigate" => match step_navigate(page, step).await {
            Ok(result) => (true, Some(result), None, false),
            Err(error) => (false, None, Some(error), true),
        },
        "wait_for_function" | "wait_for_text" => {
            let text = step.get("text").and_then(Value::as_str);
            let expr = match text {
                Some(text) => format!(
                    "document.body?document.body.innerText.includes({}):-1",
                    serde_json::to_string(text).unwrap()
                ),
                None => step
                    .get("expr")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            };
            let timeout_ms = step
                .get("timeout_ms")
                .and_then(Value::as_u64)
                .unwrap_or(5_000);
            let deadline = started + std::time::Duration::from_millis(timeout_ms);
            let mut found = page.evaluate(&expr);
            let mut waited = false;
            while !json_truthy(&found) && Instant::now() < deadline {
                page.settle(100).await;
                waited = true;
                found = page.evaluate(&expr);
            }
            if json_truthy(&found) {
                (true, Some(json!({ "waited": waited })), None, false)
            } else {
                (
                    false,
                    None,
                    Some(format!("wait timed out after {timeout_ms}ms")),
                    false,
                )
            }
        }
        "extract" => {
            let expr = step.get("expr").and_then(Value::as_str).unwrap_or("");
            let value = page.evaluate(expr);
            if value.is_null() {
                (false, None, Some("extract returned null".to_string()), false)
            } else if value.to_string().len() > MAX_EXTRACT_BYTES {
                (
                    true,
                    Some(json!({ "truncated": true, "bytes": value.to_string().len() })),
                    None,
                    false,
                )
            } else {
                (true, Some(value), None, false)
            }
        }
        "click" | "fill" | "type" | "select_option" | "press_key" | "scroll" => {
            let selector = step.get("selector").and_then(Value::as_str);
            let js = match op {
                "click" => selector.map(|s| click_js(s)),
                "fill" => step
                    .get("value")
                    .and_then(Value::as_str)
                    .map(|v| fill_js(selector.unwrap_or(""), v)),
                "type" => step
                    .get("text")
                    .and_then(Value::as_str)
                    .map(|v| type_js(selector.unwrap_or(""), v)),
                "select_option" => step
                    .get("value")
                    .and_then(Value::as_str)
                    .map(|v| select_option_js(selector.unwrap_or(""), v)),
                "press_key" => step.get("key").and_then(Value::as_str).map(press_key_js),
                _ => selector.map(|s| scroll_js(s)),
            };
            match js {
                Some(js) => {
                    let raw = page.evaluate(&js);
                    if raw.as_str() == Some("error:element not found") {
                        (
                            false,
                            None,
                            Some(format!("element not found: {}", selector.unwrap_or(""))),
                            false,
                        )
                    } else {
                        page.settle(500).await;
                        (true, None, None, false)
                    }
                }
                None => (
                    false,
                    None,
                    Some(format!("{op} step requires its parameters")),
                    false,
                ),
            }
        }
        "screenshot" => {
            let width = step.get("width").and_then(Value::as_u64).unwrap_or(1280) as f32;
            let height = step.get("height").and_then(Value::as_u64).unwrap_or(720) as f32;
            #[cfg(feature = "render")]
            {
                let _ = page
                    .prepare_screenshot_resources_until_stable(1_000)
                    .await;
                match page.screenshot((width, height)) {
                    Some(png) => match step.get("path").and_then(Value::as_str) {
                        Some(path) => match std::fs::write(path, &png) {
                            Ok(()) => (
                                true,
                                Some(json!({ "path": path, "bytes": png.len() })),
                                None,
                                false,
                            ),
                            Err(error) => (
                                false,
                                None,
                                Some(format!("screenshot write failed: {error}")),
                                false,
                            ),
                        },
                        None => (
                            true,
                            Some(json!({ "bytes": png.len(), "base64": base64_of(&png) })),
                            None,
                            false,
                        ),
                    },
                    None => (
                        false,
                        None,
                        Some("the current page has no renderable viewport".to_string()),
                        false,
                    ),
                }
            }
            #[cfg(not(feature = "render"))]
            {
                let _ = (width, height);
                (
                    false,
                    None,
                    Some("screenshot requires the render feature".to_string()),
                    false,
                )
            }
        }
        "assert" => {
            let expr = step.get("expr").and_then(Value::as_str).unwrap_or("false");
            let abort_on_fail = step
                .get("abort_on_fail")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let actual = page.evaluate(expr);
            let ok = json_truthy(&actual);
            if ok {
                (true, Some(actual.clone()), None, false)
            } else {
                (
                    false,
                    Some(actual.clone()),
                    Some(format!("assert failed: {expr} evaluated to {actual}")),
                    abort_on_fail,
                )
            }
        }
        "repeat" => {
            let times = step.get("times").and_then(Value::as_u64).unwrap_or(1);
            let max = step
                .get("max")
                .and_then(Value::as_u64)
                .unwrap_or(times)
                .min(MAX_REPEAT)
                .max(1);
            let until = step.get("until").and_then(Value::as_str).unwrap_or("");
            let empty: Vec<Value> = Vec::new();
            let inner_steps = match step.get("steps").and_then(Value::as_array) {
                Some(steps) => steps,
                None => &empty,
            };
            let mut iterations = 0u64;
            let mut inner_records = Vec::new();
            for _ in 0..times.min(max) {
                if !until.is_empty() {
                    page.settle(50).await;
                    if json_truthy(&page.evaluate(until)) {
                        break;
                    }
                }
                if budget_ms > 0 && script_started.elapsed().as_millis() as u64 > budget_ms {
                    break;
                }
                iterations += 1;
                let mut inner_stop = false;
                for inner_step in inner_steps {
                    let (record, stop) = Box::pin(execute_step(
                        page,
                        inner_step,
                        seq,
                        budget_ms,
                        script_started,
                    ))
                    .await;
                    inner_records.push(record);
                    if stop {
                        inner_stop = true;
                        break;
                    }
                }
                if inner_stop {
                    break;
                }
            }
            (
                true,
                Some(json!({ "iterations": iterations, "steps": inner_records })),
                None,
                false,
            )
        }
        other => (false, None, Some(format!("unknown op: {other}")), false),
    };
    (step_record(seq, op, ok, started, result, error), stop)
}

#[cfg(feature = "render")]
fn base64_of(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Run an automation script to completion (or budget/abort) and return the
/// structured trace. One agent round trip carries the whole chain.
pub async fn run_script(page: &mut Page, script: &Value, budget_ms: u64) -> Value {
    let started = Instant::now();
    let mut steps_out: Vec<Value> = Vec::new();

    let steps = match script.get("steps").and_then(Value::as_array) {
        Some(steps) => steps,
        None => {
            return json!({
                "ok": false,
                "error": "script requires a steps array",
                "steps": steps_out,
            });
        }
    };
    if steps.len() > MAX_STEPS {
        return json!({
            "ok": false,
            "error": format!("script has {} steps; the cap is {MAX_STEPS}", steps.len()),
            "steps": steps_out,
        });
    }

    let mut abort: Option<String> = None;
    'outer: for step in steps {
        if budget_ms > 0 && started.elapsed().as_millis() as u64 > budget_ms {
            abort = Some(format!(
                "script budget of {}ms exceeded after {} steps",
                budget_ms,
                steps_out.len()
            ));
            break;
        }
        let _op = step.get("op").and_then(Value::as_str).unwrap_or("?");
        let seq = steps_out.len() + 1;
        let (record, stop) = execute_step(page, step, seq, budget_ms, started).await;
        let detail = record
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("script aborted at a failing step")
            .to_string();
        steps_out.push(record);
        if stop {
            abort = Some(detail);
            break 'outer;
        }
    }

    let mut result = json!({
        "ok": abort.is_none(),
        "duration_ms": started.elapsed().as_millis() as u64,
        "steps": steps_out,
    });
    if let Some(error) = abort {
        result["error"] = Value::String(error);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::page::Page;
    use std::sync::Arc;

    fn page() -> Page {
        Page::new(
            "script-test".into(),
            Arc::new(crate::BrowserContext::with_storage_and_network(
                "script-test-ctx".into(),
                None,
                false,
                None,
                None,
                false,
            )),
        )
    }

    #[tokio::test]
    async fn a_full_chain_runs_in_one_round_trip() {
        let mut page = page();
        let script = json!({
            "steps": [
                { "op": "navigate", "url": "data:text/html,<title>Chain</title><p id='x'>hello</p>" },
                { "op": "wait_for_function", "expr": "document.getElementById('x') !== null", "timeout_ms": 3000 },
                { "op": "extract", "expr": "document.getElementById('x').textContent", "as": "text" },
                { "op": "assert", "expr": "document.title === 'Chain'" }
            ]
        });
        let trace = run_script(&mut page, &script, 0).await;
        assert_eq!(trace["ok"], true, "trace: {trace}");
        let steps = trace["steps"].as_array().unwrap();
        assert_eq!(steps.len(), 4);
        assert_eq!(steps[2]["result"], json!("hello"));
        assert_eq!(steps[3]["ok"], true);
    }

    #[tokio::test]
    async fn a_failing_assert_aborts_and_keeps_the_trace() {
        let mut page = page();
        let script = json!({
            "steps": [
                { "op": "navigate", "url": "data:text/html,<p>one</p>" },
                { "op": "assert", "expr": "false", "abort_on_fail": true },
                { "op": "extract", "expr": "document.body.innerText" }
            ]
        });
        let trace = run_script(&mut page, &script, 0).await;
        assert_eq!(trace["ok"], false);
        assert!(trace["error"].as_str().unwrap().contains("assert failed"));
        let steps = trace["steps"].as_array().unwrap();
        assert_eq!(steps.len(), 2, "the step after an aborting assert must not run: {trace}");
        assert_eq!(steps[1]["ok"], false);
    }

    #[tokio::test]
    async fn a_failing_navigation_aborts_the_script() {
        let mut page = page();
        let script = json!({
            "steps": [
                { "op": "navigate", "url": "data:text/html,<p>ok</p>" },
                { "op": "navigate", "url": "http://127.0.0.1:1/definitely-down" },
                { "op": "extract", "expr": "1" }
            ]
        });
        let trace = run_script(&mut page, &script, 0).await;
        assert_eq!(trace["ok"], false);
        assert_eq!(trace["steps"].as_array().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn repeat_is_capped_by_max() {
        let mut page = page();
        let script = json!({
            "steps": [
                { "op": "navigate", "url": "data:text/html,<p>base</p>" },
                { "op": "repeat", "times": 100, "max": 5, "steps": [
                    { "op": "extract", "expr": "1" }
                ]}
            ]
        });
        let trace = run_script(&mut page, &script, 0).await;
        let repeat = &trace["steps"][1];
        assert_eq!(repeat["ok"], true);
        assert_eq!(repeat["result"]["iterations"], 5, "max must cap the loop: {repeat}");
    }

    #[tokio::test]
    async fn repeat_stops_early_when_until_is_true() {
        let mut page = page();
        let script = json!({
            "steps": [
                { "op": "navigate", "url": "data:text/html,<script>var n=0;setInterval(function(){n++},5);</script><p>x</p>" },
                { "op": "repeat", "times": 50, "until": "n >= 3", "steps": [
                    { "op": "extract", "expr": "n" }
                ]}
            ]
        });
        let trace = run_script(&mut page, &script, 0).await;
        let iterations = trace["steps"][1]["result"]["iterations"].as_u64().unwrap();
        assert!(iterations < 50, "until must stop the loop early, ran {iterations}");
    }

    #[tokio::test]
    async fn budget_cuts_a_runaway_script() {
        let mut page = page();
        let script = json!({
            "budget_ms": 1,
            "steps": [
                { "op": "navigate", "url": "data:text/html,<p>base</p>" },
                { "op": "repeat", "times": 200, "steps": [
                    { "op": "wait_for_function", "expr": "false", "timeout_ms": 60000 }
                ]}
            ]
        });
        let started = Instant::now();
        let trace = run_script(&mut page, &script, 1).await;
        assert_eq!(trace["ok"], false);
        assert!(trace["error"].as_str().unwrap().contains("budget"));
        assert!(
            started.elapsed().as_millis() < 10_000,
            "the budget must stop the script, took {}ms",
            started.elapsed().as_millis()
        );
    }

    #[tokio::test]
    async fn unknown_ops_are_recorded_not_fatal() {
        let mut page = page();
        let script = json!({
            "steps": [
                { "op": "navigate", "url": "data:text/html,<p>x</p>" },
                { "op": "mystery" },
                { "op": "extract", "expr": "1" }
            ]
        });
        let trace = run_script(&mut page, &script, 0).await;
        assert_eq!(trace["ok"], true, "an unknown op is recorded, the chain continues: {trace}");
        assert_eq!(trace["steps"][1]["ok"], false);
        assert!(trace["steps"][1]["error"]
            .as_str()
            .unwrap()
            .contains("unknown op"));
    }

    #[tokio::test]
    async fn a_screenshot_step_writes_through_the_stability_gate() {
        let mut page = page();
        let path = std::env::temp_dir().join("obscura-script-shot.png");
        let _ = std::fs::remove_file(&path);
        let script = json!({
            "steps": [
                { "op": "navigate", "url": "data:text/html,<title>Shot</title><p>hello</p>" },
                { "op": "screenshot", "path": path.to_str().unwrap(), "width": 400, "height": 300 }
            ]
        });
        let trace = run_script(&mut page, &script, 0).await;
        assert_eq!(trace["ok"], true, "trace: {trace}");
        assert!(trace["steps"][1]["result"]["bytes"].as_u64().unwrap() > 0);
        assert!(path.exists(), "the PNG must be written");
        assert_eq!(std::fs::read(&path).unwrap()[0..7], [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A]);
        let _ = std::fs::remove_file(&path);
    }
}
