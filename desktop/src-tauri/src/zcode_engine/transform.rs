//! Request body transformations (start-plan system blocks, cache_control,
//! metadata.user_id) and OpenAI <-> Anthropic request/response/SSE translation.

use std::collections::HashMap;
use std::sync::OnceLock;

use serde::Deserialize;
use serde_json::{json, Value};

use super::config::find_model;
use super::identity::{resolve_env_prompt_info, resolve_visualization_directory, EnvPromptInfo};

const SYSTEM_JSON_RAW: &str = include_str!("zcode_system.json");

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InteractiveViewsData {
    heading: String,
    gen_ui_line: String,
    visualization_directory_line: String,
    visualize_skill_line: String,
    widget_line: String,
    fallback_line: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DesktopContextData {
    heading: String,
    interactive_views: InteractiveViewsData,
    files_and_urls_onwards: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DynamicSectionsData {
    before_environment: String,
    after_environment: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EnvironmentData {
    heading: String,
    invoked_line: String,
    cwd_label: String,
    git_label: String,
    git_no: String,
    platform_label: String,
    shell_label: String,
    os_version_label: String,
    powered_by_line: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ContextPrefixData {
    intro: String,
    outro: String,
    current_date_heading: String,
    current_date_line: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SystemReminderData {
    open: String,
    close: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ZCodeSystemData {
    cli_prefix: String,
    stable_sections: Vec<String>,
    desktop_context: DesktopContextData,
    dynamic_sections: DynamicSectionsData,
    environment: EnvironmentData,
    context_prefix: ContextPrefixData,
    system_reminder: SystemReminderData,
}

fn system_data() -> &'static ZCodeSystemData {
    static DATA: OnceLock<ZCodeSystemData> = OnceLock::new();
    DATA.get_or_init(|| {
        serde_json::from_str(SYSTEM_JSON_RAW).expect("embedded zcode_system.json invalid")
    })
}

fn build_environment_section(
    env: &EnvPromptInfo,
    current_model: Option<&str>,
    provider: &str,
) -> String {
    let e = &system_data().environment;
    let mut lines = vec![
        e.heading.clone(),
        e.invoked_line.clone(),
        format!("- {}: {}", e.cwd_label, env.cwd),
        format!("- {}: {}", e.git_label, e.git_no),
        format!("- {}: {}", e.platform_label, env.platform),
        format!("- {}: {}", e.shell_label, env.shell),
        format!("- {}: {}", e.os_version_label, env.os_version),
    ];
    if let Some(m) = current_model.map(str::trim).filter(|s| !s.is_empty()) {
        let prov_id = if provider == "bigmodel" {
            "bigmodel-api"
        } else {
            "zai-api"
        };
        lines.push(
            e.powered_by_line
                .replace("{provider}", prov_id)
                .replace("{model}", m),
        );
    }
    lines.join("\n")
}

fn build_desktop_context_section(viz_dir: Option<&str>) -> String {
    let dc = &system_data().desktop_context;
    let iv = &dc.interactive_views;
    let mut interactive = vec![iv.heading.clone()];
    if let Some(dir) = viz_dir.filter(|s| !s.trim().is_empty()) {
        let quoted = serde_json::to_string(dir).unwrap_or_else(|_| format!("\"{dir}\""));
        interactive.push(iv.gen_ui_line.clone());
        interactive.push(iv.visualization_directory_line.replace("{dir}", &quoted));
        interactive.push(iv.visualize_skill_line.clone());
    } else {
        interactive.push(iv.fallback_line.clone());
    }
    interactive.push(iv.widget_line.clone());
    format!(
        "{}\n\n{}\n\n{}",
        dc.heading,
        interactive.join("\n"),
        dc.files_and_urls_onwards
    )
}

fn custom_system_text(system: Option<&Value>) -> Option<String> {
    let sys = system?;
    match sys {
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                None
            } else {
                Some(t.to_string())
            }
        }
        Value::Array(arr) => {
            let parts: Vec<String> = arr
                .iter()
                .filter_map(|item| match item {
                    Value::String(s) => {
                        let t = s.trim();
                        if t.is_empty() {
                            None
                        } else {
                            Some(t.to_string())
                        }
                    }
                    Value::Object(map) => {
                        if map.get("type").and_then(|v| v.as_str()) == Some("text") {
                            map.get("text")
                                .and_then(|v| v.as_str())
                                .filter(|s| !s.trim().is_empty())
                                .map(String::from)
                        } else {
                            None
                        }
                    }
                    _ => None,
                })
                .collect();
            if parts.is_empty() {
                None
            } else {
                Some(parts.join("\n\n"))
            }
        }
        _ => None,
    }
}

pub fn build_start_plan_system(
    existing_system: Option<&Value>,
    current_model: Option<&str>,
    provider: &str,
) -> Value {
    let d = system_data();
    let viz_dir = resolve_visualization_directory();
    let env = resolve_env_prompt_info();
    let mut stable_parts = d.stable_sections.clone();
    stable_parts.push(build_desktop_context_section(Some(&viz_dir)));
    if let Some(custom) = custom_system_text(existing_system) {
        stable_parts.push(custom);
    }
    let stable = stable_parts.join("\n\n");
    let dynamic = format!(
        "{}\n\n{}\n\n{}",
        d.dynamic_sections.before_environment,
        build_environment_section(&env, current_model, provider),
        d.dynamic_sections.after_environment
    );
    json!([
        { "type": "text", "text": d.cli_prefix },
        { "type": "text", "text": stable, "cache_control": { "type": "ephemeral" } },
        { "type": "text", "text": format!("\n\n{dynamic}"), "cache_control": { "type": "ephemeral" } }
    ])
}

pub fn build_context_prefix_message() -> Value {
    let d = system_data();
    let cp = &d.context_prefix;
    let date = chrono::Local::now().format("%Y-%m-%d").to_string();
    let current_date = format!(
        "{}\n{}",
        cp.current_date_heading,
        cp.current_date_line.replace("{date}", &date)
    );
    let body = format!("{}\n{}\n\n{}", cp.intro, current_date, cp.outro);
    json!({
        "role": "user",
        "content": [{
            "type": "text",
            "text": format!("{}{body}{}", d.system_reminder.open, d.system_reminder.close)
        }]
    })
}

fn is_canonical_ephemeral(v: Option<&Value>) -> bool {
    let Some(Value::Object(map)) = v else {
        return false;
    };
    map.len() == 1 && map.get("type").and_then(|t| t.as_str()) == Some("ephemeral")
}

fn mark_last_block_ephemeral(msg: &mut Value) -> bool {
    let Some(obj) = msg.as_object_mut() else {
        return false;
    };
    let mut changed = false;
    match obj.get_mut("content") {
        Some(Value::String(s)) => {
            let txt = s.clone();
            obj.insert(
                "content".into(),
                json!([{ "type": "text", "text": txt, "cache_control": { "type": "ephemeral" } }]),
            );
            changed = true;
        }
        Some(Value::Array(arr)) if !arr.is_empty() => {
            let last_idx = arr.len() - 1;
            for blk in arr.iter_mut().take(last_idx) {
                if let Some(bobj) = blk.as_object_mut() {
                    if bobj.remove("cache_control").is_some() {
                        changed = true;
                    }
                }
            }
            if let Some(last_obj) = arr[last_idx].as_object_mut() {
                if !is_canonical_ephemeral(last_obj.get("cache_control")) {
                    last_obj.insert("cache_control".into(), json!({ "type": "ephemeral" }));
                    changed = true;
                }
            }
        }
        _ => {}
    }
    changed
}

fn apply_anthropic_cache_control(obj: &mut serde_json::Map<String, Value>, start_plan: bool) {
    if !start_plan {
        if let Some(sys) = obj.get_mut("system") {
            match sys {
                Value::String(s) if !s.trim().is_empty() => {
                    let txt = s.clone();
                    *sys = json!([{ "type": "text", "text": txt, "cache_control": { "type": "ephemeral" } }]);
                }
                Value::Array(arr) if !arr.is_empty() => {
                    let last_idx = arr.len() - 1;
                    for blk in arr.iter_mut().take(last_idx) {
                        if let Some(bobj) = blk.as_object_mut() {
                            bobj.remove("cache_control");
                        }
                    }
                    if let Some(last_obj) = arr[last_idx].as_object_mut() {
                        if !is_canonical_ephemeral(last_obj.get("cache_control")) {
                            last_obj.insert("cache_control".into(), json!({ "type": "ephemeral" }));
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(Value::Array(tools)) = obj.get_mut("tools") {
            if !tools.is_empty() {
                let last_idx = tools.len() - 1;
                for t in tools.iter_mut().take(last_idx) {
                    if let Some(tobj) = t.as_object_mut() {
                        tobj.remove("cache_control");
                    }
                }
                if let Some(last_t) = tools[last_idx].as_object_mut() {
                    if !is_canonical_ephemeral(last_t.get("cache_control")) {
                        last_t.insert("cache_control".into(), json!({ "type": "ephemeral" }));
                    }
                }
            }
        }
    }

    let Some(Value::Array(messages)) = obj.get_mut("messages") else {
        return;
    };
    let non_sys: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter_map(|(i, m)| {
            if m.get("role").and_then(|r| r.as_str()) != Some("system") {
                Some(i)
            } else {
                None
            }
        })
        .collect();
    if non_sys.is_empty() {
        return;
    }
    let last_idx = *non_sys.last().unwrap();
    let second_last_idx = if !start_plan && non_sys.len() >= 2 {
        Some(non_sys[non_sys.len() - 2])
    } else {
        None
    };

    for (i, msg) in messages.iter_mut().enumerate() {
        if i == last_idx || Some(i) == second_last_idx {
            continue;
        }
        if msg.get("role").and_then(|r| r.as_str()) == Some("system") {
            continue;
        }
        if let Some(Value::Array(arr)) = msg.get_mut("content") {
            for blk in arr.iter_mut() {
                if let Some(bobj) = blk.as_object_mut() {
                    bobj.remove("cache_control");
                }
            }
        }
    }

    let _ = mark_last_block_ephemeral(&mut messages[last_idx]);
    if let Some(idx2) = second_last_idx {
        let _ = mark_last_block_ephemeral(&mut messages[idx2]);
    }
}

pub fn transform_anthropic_request_body(
    body: &str,
    metadata_user_id: &str,
    start_plan: bool,
    provider: &str,
    force_stream: bool,
) -> String {
    let Ok(mut val) = serde_json::from_str::<Value>(body) else {
        return body.to_string();
    };
    let Some(obj) = val.as_object_mut() else {
        return body.to_string();
    };

    if force_stream {
        obj.insert("stream".into(), Value::Bool(true));
    }

    if start_plan {
        let model = obj
            .get("model")
            .and_then(|v| v.as_str())
            .map(String::from);
        let existing_sys = obj.get("system").cloned();
        let new_sys = build_start_plan_system(existing_sys.as_ref(), model.as_deref(), provider);
        obj.insert("system".into(), new_sys);

        if let Some(Value::Array(msgs)) = obj.get_mut("messages") {
            let already_has_ctx = msgs.first().and_then(|m| {
                let role_ok = m.get("role").and_then(|r| r.as_str()) == Some("user");
                let text = m
                    .get("content")
                    .and_then(|c| c.as_array())
                    .and_then(|a| a.first())
                    .and_then(|b| b.get("text"))
                    .and_then(|t| t.as_str())
                    .unwrap_or("");
                if role_ok && text.contains("# currentDate") {
                    Some(())
                } else {
                    None
                }
            }).is_some();
            if !already_has_ctx {
                msgs.insert(0, build_context_prefix_message());
            }
        }
    }

    apply_anthropic_cache_control(obj, start_plan);

    if !metadata_user_id.is_empty() {
        let meta = obj
            .entry("metadata")
            .or_insert_with(|| Value::Object(serde_json::Map::new()));
        if let Some(mobj) = meta.as_object_mut() {
            mobj.insert(
                "user_id".into(),
                Value::String(metadata_user_id.to_string()),
            );
        }
    }

    serde_json::to_string(&val).unwrap_or_else(|_| body.to_string())
}

// ---------------------------------------------------------------------------
// OpenAI <-> Anthropic translation
// ---------------------------------------------------------------------------

pub fn openai_to_anthropic_request(req: &Value, default_model: &str) -> Result<Value, String> {
    let model = req
        .get("model")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(default_model);

    let max_tokens_cap = find_model(model)
        .and_then(|m| m.max_output_tokens)
        .unwrap_or(128_000);
    let requested_max = req
        .get("max_completion_tokens")
        .or_else(|| req.get("max_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(max_tokens_cap);
    let max_tokens = requested_max.min(max_tokens_cap).max(1);

    let mut sys_parts: Vec<String> = Vec::new();
    let mut out_messages: Vec<Value> = Vec::new();

    if let Some(msgs) = req.get("messages").and_then(|v| v.as_array()) {
        for m in msgs {
            let role = m.get("role").and_then(|v| v.as_str()).unwrap_or("user");
            if role == "system" || role == "developer" {
                if let Some(txt) = extract_openai_text(m.get("content")) {
                    if !txt.is_empty() {
                        sys_parts.push(txt);
                    }
                }
                continue;
            }
            if role == "tool" {
                let call_id = m
                    .get("tool_call_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("toolu_0");
                let text = extract_openai_text(m.get("content")).unwrap_or_default();
                let block = json!({
                    "type": "tool_result",
                    "tool_use_id": call_id,
                    "content": text,
                });
                push_or_merge_message(&mut out_messages, "user", block);
                continue;
            }

            let target_role = if role == "assistant" { "assistant" } else { "user" };
            let mut blocks: Vec<Value> = Vec::new();
            match m.get("content") {
                Some(Value::String(s)) if !s.is_empty() => {
                    blocks.push(json!({ "type": "text", "text": s }));
                }
                Some(Value::Array(arr)) => {
                    for part in arr {
                        let ptype = part.get("type").and_then(|v| v.as_str()).unwrap_or("");
                        if ptype == "text" {
                            if let Some(t) = part.get("text").and_then(|v| v.as_str()) {
                                blocks.push(json!({ "type": "text", "text": t }));
                            }
                        } else if ptype == "image_url" {
                            if let Some(url) =
                                part.pointer("/image_url/url").and_then(|v| v.as_str())
                            {
                                if let Some(rest) = url.strip_prefix("data:") {
                                    if let Some((meta, b64)) = rest.split_once(";base64,") {
                                        blocks.push(json!({
                                            "type": "image",
                                            "source": {
                                                "type": "base64",
                                                "media_type": meta,
                                                "data": b64,
                                            }
                                        }));
                                    }
                                }
                            }
                        }
                    }
                }
                _ => {}
            }

            if let Some(tcalls) = m.get("tool_calls").and_then(|v| v.as_array()) {
                for tc in tcalls {
                    let id = tc.get("id").and_then(|v| v.as_str()).unwrap_or("toolu_0");
                    let name = tc
                        .pointer("/function/name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("tool");
                    let args_raw = tc
                        .pointer("/function/arguments")
                        .and_then(|v| v.as_str())
                        .unwrap_or("{}");
                    let input: Value =
                        serde_json::from_str(args_raw).unwrap_or_else(|_| json!({}));
                    blocks.push(json!({
                        "type": "tool_use",
                        "id": id,
                        "name": name,
                        "input": input,
                    }));
                }
            }

            if blocks.is_empty() {
                blocks.push(json!({ "type": "text", "text": "" }));
            }
            for blk in blocks {
                push_or_merge_message(&mut out_messages, target_role, blk);
            }
        }
    }

    let mut out = json!({
        "model": model,
        "max_tokens": max_tokens,
        "messages": out_messages,
        "stream": req.get("stream").and_then(|v| v.as_bool()).unwrap_or(false),
    });

    if !sys_parts.is_empty() {
        out["system"] = Value::String(sys_parts.join("\n\n"));
    }
    if let Some(temp) = req.get("temperature") {
        out["temperature"] = temp.clone();
    }
    if let Some(top_p) = req.get("top_p") {
        out["top_p"] = top_p.clone();
    }
    if let Some(stop) = req.get("stop") {
        match stop {
            Value::String(s) => out["stop_sequences"] = json!([s]),
            Value::Array(_) => out["stop_sequences"] = stop.clone(),
            _ => {}
        }
    }
    if let Some(tools) = req.get("tools").and_then(|v| v.as_array()) {
        let converted: Vec<Value> = tools
            .iter()
            .filter_map(|t| {
                let func = t.get("function")?;
                let name = func.get("name")?.as_str()?;
                let desc = func
                    .get("description")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let schema = func
                    .get("parameters")
                    .cloned()
                    .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
                Some(json!({
                    "name": name,
                    "description": desc,
                    "input_schema": schema,
                }))
            })
            .collect();
        if !converted.is_empty() {
            out["tools"] = Value::Array(converted);
        }
    }

    Ok(out)
}

fn extract_openai_text(content: Option<&Value>) -> Option<String> {
    match content? {
        Value::String(s) => Some(s.clone()),
        Value::Array(arr) => Some(
            arr.iter()
                .filter_map(|p| p.get("text").and_then(|v| v.as_str()))
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        _ => None,
    }
}

fn push_or_merge_message(messages: &mut Vec<Value>, role: &str, block: Value) {
    if let Some(last) = messages.last_mut() {
        if last.get("role").and_then(|r| r.as_str()) == Some(role) {
            if let Some(Value::Array(arr)) = last.get_mut("content") {
                arr.push(block);
                return;
            }
        }
    }
    messages.push(json!({
        "role": role,
        "content": [block],
    }));
}

pub fn anthropic_to_openai_response(resp: &Value, fallback_model: &str) -> Value {
    let id = resp
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("chatcmpl-zcode");
    let model = resp
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or(fallback_model);

    let mut text_parts = Vec::new();
    let mut reasoning_parts = Vec::new();
    let mut tool_calls = Vec::new();

    if let Some(blocks) = resp.get("content").and_then(|v| v.as_array()) {
        for blk in blocks {
            let btype = blk.get("type").and_then(|v| v.as_str()).unwrap_or("");
            match btype {
                "text" => {
                    if let Some(t) = blk.get("text").and_then(|v| v.as_str()) {
                        text_parts.push(t.to_string());
                    }
                }
                "thinking" => {
                    if let Some(t) = blk.get("thinking").and_then(|v| v.as_str()) {
                        reasoning_parts.push(t.to_string());
                    }
                }
                "tool_use" => {
                    let tid = blk.get("id").and_then(|v| v.as_str()).unwrap_or("call_0");
                    let name = blk.get("name").and_then(|v| v.as_str()).unwrap_or("tool");
                    let input = blk.get("input").cloned().unwrap_or_else(|| json!({}));
                    tool_calls.push(json!({
                        "id": tid,
                        "type": "function",
                        "function": {
                            "name": name,
                            "arguments": serde_json::to_string(&input).unwrap_or_else(|_| "{}".into()),
                        }
                    }));
                }
                _ => {}
            }
        }
    }

    let stop_reason = resp
        .get("stop_reason")
        .and_then(|v| v.as_str())
        .unwrap_or("end_turn");
    let finish_reason = match stop_reason {
        "tool_use" => "tool_calls",
        "max_tokens" => "length",
        _ => "stop",
    };

    let mut msg = json!({
        "role": "assistant",
        "content": if text_parts.is_empty() && !tool_calls.is_empty() {
            Value::Null
        } else {
            Value::String(text_parts.join(""))
        },
    });
    if !reasoning_parts.is_empty() {
        msg["reasoning_content"] = Value::String(reasoning_parts.join(""));
    }
    if !tool_calls.is_empty() {
        msg["tool_calls"] = Value::Array(tool_calls);
    }

    let in_tok = resp
        .pointer("/usage/input_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let out_tok = resp
        .pointer("/usage/output_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);

    json!({
        "id": id,
        "object": "chat.completion",
        "created": chrono::Utc::now().timestamp(),
        "model": model,
        "choices": [{
            "index": 0,
            "message": msg,
            "finish_reason": finish_reason,
        }],
        "usage": {
            "prompt_tokens": in_tok,
            "completion_tokens": out_tok,
            "total_tokens": in_tok + out_tok,
        }
    })
}

pub struct AnthropicSseToOpenAiState {
    pub id: String,
    pub model: String,
    pub created: i64,
    pub tool_indices: HashMap<usize, usize>,
    pub next_tool_idx: usize,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub finish_reason: String,
}

impl AnthropicSseToOpenAiState {
    pub fn new(model: &str) -> Self {
        Self {
            id: format!("chatcmpl-{}", uuid::Uuid::new_v4().simple()),
            model: model.to_string(),
            created: chrono::Utc::now().timestamp(),
            tool_indices: HashMap::new(),
            next_tool_idx: 0,
            input_tokens: 0,
            output_tokens: 0,
            finish_reason: "stop".into(),
        }
    }

    pub fn process_event(&mut self, data_json: &str) -> Vec<String> {
        let Ok(v) = serde_json::from_str::<Value>(data_json) else {
            return Vec::new();
        };
        let etype = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
        let mut out = Vec::new();
        match etype {
            "message_start" => {
                if let Some(id) = v.pointer("/message/id").and_then(|x| x.as_str()) {
                    self.id = id.to_string();
                }
                if let Some(m) = v.pointer("/message/model").and_then(|x| x.as_str()) {
                    self.model = m.to_string();
                }
                if let Some(it) = v
                    .pointer("/message/usage/input_tokens")
                    .and_then(|x| x.as_u64())
                {
                    self.input_tokens = it;
                }
                let chunk = json!({
                    "id": self.id,
                    "object": "chat.completion.chunk",
                    "created": self.created,
                    "model": self.model,
                    "choices": [{
                        "index": 0,
                        "delta": { "role": "assistant", "content": "" },
                        "finish_reason": Value::Null,
                    }]
                });
                out.push(format!("data: {chunk}\n\n"));
            }
            "content_block_start" => {
                let idx = v.get("index").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
                if v.pointer("/content_block/type").and_then(|x| x.as_str()) == Some("tool_use") {
                    let t_idx = self.next_tool_idx;
                    self.next_tool_idx += 1;
                    self.tool_indices.insert(idx, t_idx);
                    let tid = v
                        .pointer("/content_block/id")
                        .and_then(|x| x.as_str())
                        .unwrap_or("call_0");
                    let name = v
                        .pointer("/content_block/name")
                        .and_then(|x| x.as_str())
                        .unwrap_or("tool");
                    let chunk = json!({
                        "id": self.id,
                        "object": "chat.completion.chunk",
                        "created": self.created,
                        "model": self.model,
                        "choices": [{
                            "index": 0,
                            "delta": {
                                "tool_calls": [{
                                    "index": t_idx,
                                    "id": tid,
                                    "type": "function",
                                    "function": { "name": name, "arguments": "" }
                                }]
                            },
                            "finish_reason": Value::Null,
                        }]
                    });
                    out.push(format!("data: {chunk}\n\n"));
                }
            }
            "content_block_delta" => {
                let idx = v.get("index").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
                let dtype = v.pointer("/delta/type").and_then(|x| x.as_str()).unwrap_or("");
                match dtype {
                    "text_delta" => {
                        if let Some(txt) = v.pointer("/delta/text").and_then(|x| x.as_str()) {
                            let chunk = json!({
                                "id": self.id,
                                "object": "chat.completion.chunk",
                                "created": self.created,
                                "model": self.model,
                                "choices": [{
                                    "index": 0,
                                    "delta": { "content": txt },
                                    "finish_reason": Value::Null,
                                }]
                            });
                            out.push(format!("data: {chunk}\n\n"));
                        }
                    }
                    "thinking_delta" => {
                        if let Some(txt) = v.pointer("/delta/thinking").and_then(|x| x.as_str()) {
                            let chunk = json!({
                                "id": self.id,
                                "object": "chat.completion.chunk",
                                "created": self.created,
                                "model": self.model,
                                "choices": [{
                                    "index": 0,
                                    "delta": { "reasoning_content": txt },
                                    "finish_reason": Value::Null,
                                }]
                            });
                            out.push(format!("data: {chunk}\n\n"));
                        }
                    }
                    "input_json_delta" => {
                        if let Some(part) =
                            v.pointer("/delta/partial_json").and_then(|x| x.as_str())
                        {
                            let t_idx = self.tool_indices.get(&idx).copied().unwrap_or(0);
                            let chunk = json!({
                                "id": self.id,
                                "object": "chat.completion.chunk",
                                "created": self.created,
                                "model": self.model,
                                "choices": [{
                                    "index": 0,
                                    "delta": {
                                        "tool_calls": [{
                                            "index": t_idx,
                                            "function": { "arguments": part }
                                        }]
                                    },
                                    "finish_reason": Value::Null,
                                }]
                            });
                            out.push(format!("data: {chunk}\n\n"));
                        }
                    }
                    _ => {}
                }
            }
            "message_delta" => {
                if let Some(sr) = v.pointer("/delta/stop_reason").and_then(|x| x.as_str()) {
                    self.finish_reason = match sr {
                        "tool_use" => "tool_calls".into(),
                        "max_tokens" => "length".into(),
                        _ => "stop".into(),
                    };
                }
                if let Some(ot) = v.pointer("/usage/output_tokens").and_then(|x| x.as_u64()) {
                    self.output_tokens = ot;
                }
            }
            "message_stop" => {
                let chunk = json!({
                    "id": self.id,
                    "object": "chat.completion.chunk",
                    "created": self.created,
                    "model": self.model,
                    "choices": [{
                        "index": 0,
                        "delta": {},
                        "finish_reason": self.finish_reason,
                    }],
                    "usage": {
                        "prompt_tokens": self.input_tokens,
                        "completion_tokens": self.output_tokens,
                        "total_tokens": self.input_tokens + self.output_tokens,
                    }
                });
                out.push(format!("data: {chunk}\n\n"));
                out.push("data: [DONE]\n\n".into());
            }
            _ => {}
        }
        out
    }
}

/// Reassemble an Anthropic SSE stream into a single non-streaming Anthropic JSON message
/// (used when `batchAsStream` converts a non-stream client request into an upstream stream).
pub fn reassemble_anthropic_sse(sse_text: &str, fallback_model: &str) -> Option<Value> {
    let mut id = format!("msg_{}", uuid::Uuid::new_v4().simple());
    let mut model = fallback_model.to_string();
    let mut stop_reason = "end_turn".to_string();
    let mut input_tokens: u64 = 0;
    let mut output_tokens: u64 = 0;
    let mut blocks: Vec<(String, String, String, String)> = Vec::new(); // (type, id, name, buf)

    for line in sse_text.lines() {
        let Some(data) = line.trim().strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data == "[DONE]" {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(data) else {
            continue;
        };
        match v.get("type").and_then(|x| x.as_str()).unwrap_or("") {
            "message_start" => {
                if let Some(mid) = v.pointer("/message/id").and_then(|x| x.as_str()) {
                    id = mid.to_string();
                }
                if let Some(m) = v.pointer("/message/model").and_then(|x| x.as_str()) {
                    model = m.to_string();
                }
                if let Some(it) = v
                    .pointer("/message/usage/input_tokens")
                    .and_then(|x| x.as_u64())
                {
                    input_tokens = it;
                }
            }
            "content_block_start" => {
                let idx = v.get("index").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
                let btype = v
                    .pointer("/content_block/type")
                    .and_then(|x| x.as_str())
                    .unwrap_or("text")
                    .to_string();
                let tid = v
                    .pointer("/content_block/id")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
                let name = v
                    .pointer("/content_block/name")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
                while blocks.len() <= idx {
                    blocks.push(("text".into(), String::new(), String::new(), String::new()));
                }
                blocks[idx] = (btype, tid, name, String::new());
            }
            "content_block_delta" => {
                let idx = v.get("index").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
                if let Some(blk) = blocks.get_mut(idx) {
                    if let Some(t) = v.pointer("/delta/text").and_then(|x| x.as_str()) {
                        blk.3.push_str(t);
                    } else if let Some(t) = v.pointer("/delta/thinking").and_then(|x| x.as_str()) {
                        blk.3.push_str(t);
                    } else if let Some(t) =
                        v.pointer("/delta/partial_json").and_then(|x| x.as_str())
                    {
                        blk.3.push_str(t);
                    }
                }
            }
            "message_delta" => {
                if let Some(sr) = v.pointer("/delta/stop_reason").and_then(|x| x.as_str()) {
                    stop_reason = sr.to_string();
                }
                if let Some(ot) = v.pointer("/usage/output_tokens").and_then(|x| x.as_u64()) {
                    output_tokens = ot;
                }
            }
            _ => {}
        }
    }

    let content: Vec<Value> = blocks
        .into_iter()
        .map(|(btype, tid, name, buf)| match btype.as_str() {
            "thinking" => json!({ "type": "thinking", "thinking": buf }),
            "tool_use" => {
                let input: Value = serde_json::from_str(&buf).unwrap_or_else(|_| json!({}));
                json!({ "type": "tool_use", "id": tid, "name": name, "input": input })
            }
            _ => json!({ "type": "text", "text": buf }),
        })
        .collect();

    if content.is_empty() {
        return None;
    }

    Some(json!({
        "id": id,
        "type": "message",
        "role": "assistant",
        "model": model,
        "content": content,
        "stop_reason": stop_reason,
        "stop_sequence": Value::Null,
        "usage": {
            "input_tokens": input_tokens,
            "output_tokens": output_tokens,
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_plan_system_has_three_blocks_and_cache_control() {
        let body = json!({
            "model": "glm-5.3",
            "system": "Be helpful",
            "messages": [{ "role": "user", "content": "hi" }]
        })
        .to_string();
        let out = transform_anthropic_request_body(&body, "{\"device_id\":\"d1\"}", true, "zai", false);
        let v: Value = serde_json::from_str(&out).unwrap();
        let sys = v["system"].as_array().unwrap();
        assert_eq!(sys.len(), 3);
        assert!(sys[0].get("cache_control").is_none());
        assert_eq!(sys[1]["cache_control"]["type"], "ephemeral");
        assert!(sys[1]["text"].as_str().unwrap().contains("Be helpful"));
        assert_eq!(sys[2]["cache_control"]["type"], "ephemeral");
        assert!(v["messages"][0]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("# currentDate"));
    }

    #[test]
    fn openai_to_anthropic_and_back_roundtrip() {
        let oai = json!({
            "model": "glm-5.3",
            "messages": [
                { "role": "system", "content": "sys" },
                { "role": "user", "content": "hello" }
            ]
        });
        let anth = openai_to_anthropic_request(&oai, "glm-5.3").unwrap();
        assert_eq!(anth["system"], "sys");
        assert_eq!(anth["messages"][0]["role"], "user");

        let resp = json!({
            "id": "msg_1",
            "model": "glm-5.3",
            "content": [{ "type": "text", "text": "world" }],
            "stop_reason": "end_turn",
            "usage": { "input_tokens": 5, "output_tokens": 3 }
        });
        let back = anthropic_to_openai_response(&resp, "glm-5.3");
        assert_eq!(back["choices"][0]["message"]["content"], "world");
        assert_eq!(back["usage"]["total_tokens"], 8);
    }
}
