//! Hardware-agnostic spatial sign/poster vision translation handler (`POST /vision/translate`).

use std::time::Instant;

use axum::{Json, extract::State, http::StatusCode, response::IntoResponse};
use serde::Deserialize;
use serde_json::{Value, json};
use xrtranslate_prompt::{PromptMessage, PromptMessageRole};
use xrtranslate_protocol::{
    AskError, AskTarget, NormalizedRect, VisionSourceBlock, VisionTranslateRequest,
    VisionTranslateResponse, VisionTranslatedBlock,
};

use crate::{BackendState, InferenceWorkload};

#[derive(Debug, Deserialize)]
struct ParsedVisionPayload {
    #[serde(default)]
    title: String,
    #[serde(default)]
    translated_summary: String,
    #[serde(default)]
    blocks: Vec<ParsedVisionBlock>,
}

#[derive(Debug, Deserialize)]
struct ParsedVisionBlock {
    #[serde(default)]
    source_text: String,
    #[serde(default)]
    translated_text: String,
}

#[derive(Debug, Deserialize)]
struct ParsedOcrPayload {
    #[serde(default)]
    title: String,
    #[serde(default)]
    translated_summary: String,
    #[serde(default)]
    translations: Vec<String>,
}

fn response_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "title": { "type": "string" },
            "translated_summary": { "type": "string" },
            "blocks": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "source_text": { "type": "string" },
                        "translated_text": { "type": "string" }
                    },
                    "required": ["source_text", "translated_text"]
                }
            }
        },
        "required": ["title", "translated_summary", "blocks"]
    })
}

fn ocr_response_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "title": { "type": "string" },
            "translated_summary": { "type": "string" },
            "translations": {
                "type": "array",
                "items": { "type": "string" }
            }
        },
        "required": ["title", "translated_summary", "translations"]
    })
}

pub(crate) async fn handle(
    State(state): State<BackendState>,
    Json(request): Json<VisionTranslateRequest>,
) -> impl IntoResponse {
    if let Err(error) = request.validate() {
        return (StatusCode::BAD_REQUEST, Json(AskError::from(error))).into_response();
    }

    let started = Instant::now();
    let target_lang = if request.target_lang.trim().is_empty() {
        "zh".to_owned()
    } else {
        request.target_lang.trim().to_owned()
    };
    let source_lang = if request.source_lang.trim().is_empty() {
        "auto".to_owned()
    } else {
        request.source_lang.trim().to_owned()
    };
    let context_hint = request
        .context_hint
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let non_empty_ocr: Vec<VisionSourceBlock> = request
        .ocr_blocks
        .iter()
        .filter(|block| !block.text.trim().is_empty())
        .cloned()
        .collect();

    let _permit = state
        .inference_scheduler
        .acquire_translation(InferenceWorkload::Offline)
        .await;

    if let Some(image_data_url) = request.image_data_url.as_deref() {
        match run_vlm_translation(
            &state,
            image_data_url,
            &source_lang,
            &target_lang,
            context_hint.as_deref(),
        )
        .await
        {
            Ok(mut response) => {
                response.elapsed_ms = started.elapsed().as_millis() as u64;
                return (StatusCode::OK, Json(response)).into_response();
            }
            Err(vlm_error) if non_empty_ocr.is_empty() => {
                return (StatusCode::BAD_GATEWAY, Json(AskError::from(vlm_error))).into_response();
            }
            Err(vlm_error) => {
                tracing::warn!(
                    error = %vlm_error,
                    "VLM image translation failed; falling back to device OCR blocks"
                );
            }
        }
    }

    match run_ocr_blocks_translation(
        &state,
        &non_empty_ocr,
        &source_lang,
        &target_lang,
        context_hint.as_deref(),
    )
    .await
    {
        Ok(mut response) => {
            response.elapsed_ms = started.elapsed().as_millis() as u64;
            (StatusCode::OK, Json(response)).into_response()
        }
        Err(error) => (StatusCode::BAD_GATEWAY, Json(AskError::from(error))).into_response(),
    }
}

async fn run_vlm_translation(
    state: &BackendState,
    image_data_url: &str,
    source_lang: &str,
    target_lang: &str,
    context_hint: Option<&str>,
) -> Result<VisionTranslateResponse, String> {
    let inference = match state.prepare_text(AskTarget::Agent).await {
        Ok(agent) => agent,
        Err(_) => state.prepare_text(AskTarget::Translation).await?,
    };
    let hint_line = context_hint
        .map(|hint| format!("\nScene context hint: {hint}"))
        .unwrap_or_default();
    let prompt = format!(
        "Read the visible text in this cropped sign, poster, or label image and translate it cleanly from {source_lang} into {target_lang}.{hint_line}\n\
         Return strict JSON with this exact shape:\n\
         {{\"title\":\"short natural translated heading\",\"translated_summary\":\"concise readable translation of key content\",\"blocks\":[{{\"source_text\":\"original text\",\"translated_text\":\"translated text\"}}]}}"
    );
    let schema = response_schema();
    let raw = inference
        .ask_vision(&prompt, image_data_url, Some(&schema))
        .await
        .map_err(|error| format!("Vision ask failed: {error}"))?;
    Ok(parse_vlm_output(&raw))
}

async fn run_ocr_blocks_translation(
    state: &BackendState,
    ocr_blocks: &[VisionSourceBlock],
    source_lang: &str,
    target_lang: &str,
    context_hint: Option<&str>,
) -> Result<VisionTranslateResponse, String> {
    let inference = state.prepare_text(AskTarget::Translation).await?;
    let numbered: Vec<String> = ocr_blocks
        .iter()
        .enumerate()
        .map(|(index, block)| format!("[{}] {}", index + 1, block.text.trim()))
        .collect();
    let hint_line = context_hint
        .map(|hint| format!("\nContext hint: {hint}"))
        .unwrap_or_default();
    let prompt = format!(
        "Translate each OCR line from {source_lang} into {target_lang}, keeping concise natural phrasing suitable for a spatial sign card in MR.{hint_line}\n\
         Input lines:\n{}\n\n\
         Return strict JSON: {{\"title\":\"short heading\",\"translated_summary\":\"overall concise translation\",\"translations\":[\"line 1 translation\", ...]}} with {} translations in order.",
        numbered.join("\n"),
        ocr_blocks.len(),
    );
    let schema = ocr_response_schema();
    let messages = [PromptMessage {
        role: PromptMessageRole::User,
        content: prompt,
    }];
    let raw = inference
        .ask(&messages, Some(&schema), None)
        .await
        .map_err(|error| format!("OCR translation ask failed: {error}"))?;
    Ok(parse_ocr_output(&raw, ocr_blocks))
}

fn strip_code_fences(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(after_start) = trimmed.strip_prefix("```") {
        let body = after_start
            .split_once('\n')
            .map(|(_, rest)| rest)
            .unwrap_or(after_start);
        return body.strip_suffix("```").unwrap_or(body).trim();
    }
    trimmed
}

fn parse_vlm_output(raw: &str) -> VisionTranslateResponse {
    let clean = strip_code_fences(raw);
    if let Ok(parsed) = serde_json::from_str::<ParsedVisionPayload>(clean) {
        let blocks: Vec<VisionTranslatedBlock> = parsed
            .blocks
            .into_iter()
            .filter(|b| !b.source_text.trim().is_empty() || !b.translated_text.trim().is_empty())
            .map(|b| VisionTranslatedBlock {
                source_text: b.source_text.trim().to_owned(),
                translated_text: b.translated_text.trim().to_owned(),
                bbox: None,
            })
            .collect();
        let summary = if parsed.translated_summary.trim().is_empty() {
            blocks
                .iter()
                .map(|b| b.translated_text.as_str())
                .filter(|t| !t.is_empty())
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            parsed.translated_summary.trim().to_owned()
        };
        let title = if parsed.title.trim().is_empty() {
            summary.lines().next().unwrap_or("实景译文").chars().take(28).collect()
        } else {
            parsed.title.trim().to_owned()
        };
        return VisionTranslateResponse {
            title,
            translated_summary: summary,
            blocks,
            mode_used: "vlm_image".to_owned(),
            elapsed_ms: 0,
        };
    }

    let fallback_summary = clean.to_owned();
    let fallback_title = fallback_summary
        .lines()
        .next()
        .unwrap_or("实景译文")
        .chars()
        .take(28)
        .collect();
    VisionTranslateResponse {
        title: fallback_title,
        translated_summary: fallback_summary.clone(),
        blocks: vec![VisionTranslatedBlock {
            source_text: String::new(),
            translated_text: fallback_summary,
            bbox: None,
        }],
        mode_used: "vlm_image".to_owned(),
        elapsed_ms: 0,
    }
}

fn parse_ocr_output(raw: &str, sources: &[VisionSourceBlock]) -> VisionTranslateResponse {
    let clean = strip_code_fences(raw);
    if let Ok(parsed) = serde_json::from_str::<ParsedOcrPayload>(clean) {
        let blocks: Vec<VisionTranslatedBlock> = sources
            .iter()
            .enumerate()
            .map(|(index, src)| VisionTranslatedBlock {
                source_text: src.text.trim().to_owned(),
                translated_text: parsed
                    .translations
                    .get(index)
                    .map(|s| s.trim().to_owned())
                    .unwrap_or_default(),
                bbox: src.bbox.map(NormalizedRect::clamped),
            })
            .collect();
        let summary = if parsed.translated_summary.trim().is_empty() {
            blocks
                .iter()
                .map(|b| b.translated_text.as_str())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            parsed.translated_summary.trim().to_owned()
        };
        let title = if parsed.title.trim().is_empty() {
            summary.lines().next().unwrap_or("实景译文").chars().take(28).collect()
        } else {
            parsed.title.trim().to_owned()
        };
        return VisionTranslateResponse {
            title,
            translated_summary: summary,
            blocks,
            mode_used: "ocr_text_mt".to_owned(),
            elapsed_ms: 0,
        };
    }

    let lines: Vec<String> = clean
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();
    let blocks: Vec<VisionTranslatedBlock> = sources
        .iter()
        .enumerate()
        .map(|(index, src)| VisionTranslatedBlock {
            source_text: src.text.trim().to_owned(),
            translated_text: lines.get(index).cloned().unwrap_or_else(|| clean.to_owned()),
            bbox: src.bbox.map(NormalizedRect::clamped),
        })
        .collect();
    VisionTranslateResponse {
        title: clean.lines().next().unwrap_or("实景译文").chars().take(28).collect(),
        translated_summary: clean.to_owned(),
        blocks,
        mode_used: "ocr_text_mt".to_owned(),
        elapsed_ms: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, routing::post};
    use std::sync::Arc;

    async fn mock_state(reply_content: &'static str) -> (BackendState, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1/chat/completions", listener.local_addr().unwrap());
        let mock = Router::new().route(
            "/v1/chat/completions",
            post(move |Json(_body): Json<Value>| async move {
                Json(json!({
                    "choices": [{
                        "message": {"role": "assistant", "content": reply_content},
                        "finish_reason": "stop"
                    }]
                }))
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        let temp = tempfile::tempdir().unwrap();
        let config = crate::AppConfig::from_value(json!({
            "asr": {"provider": "qwen", "providers": {"qwen": {"api_key": "test-only"}}},
            "translation": {
                "provider": "fixture",
                "providers": {
                    "fixture": {
                        "connector": "openai-chat",
                        "url": url,
                        "model": "vision-fixture",
                        "api_key": "test-only",
                        "capabilities": {"supports_ask": true}
                    }
                }
            }
        }))
        .unwrap();
        let state = BackendState {
            model_plan: Arc::new(crate::NativeProviderPlan::resolve(&config, temp.path()).unwrap()),
            config,
            corpus_client: crate::CorpusClient::new("http://127.0.0.1:1").unwrap(),
            contexts: crate::ContextRegistry::new(8192),
            project_root: temp.path().to_owned(),
            runtime_root: temp.path().to_owned(),
            identity: Arc::new(tokio::sync::RwLock::new(
                xrtranslate_config::ServerIdentity {
                    instance_id: "test-instance".to_owned(),
                    display_name: "test-pc".to_owned(),
                },
            )),
            lan_advertiser: None,
            connected_devices: Default::default(),
            live_vad_defaults: Arc::new(
                tokio::sync::watch::channel(xrtranslate_protocol::HostVadDefaultsUpdate {
                    microphone_vad_threshold: 0.3,
                    microphone_vad_silence_ms: 240,
                    system_audio_vad_threshold: 0.3,
                    system_audio_vad_silence_ms: 240,
                })
                .0,
            ),
            onnx_runtime: Default::default(),
            translation_service: Default::default(),
            audio_runtime: Default::default(),
            text_inference: Default::default(),
            agent_runtime: Default::default(),
            speech_runtime: Default::default(),
            manage_models: false,
            model_start_timeout: 1,
            next_session_id: Arc::new(std::sync::atomic::AtomicU64::new(1)),
            inference_scheduler: crate::InferenceScheduler::new(1, 1),
        };
        (state, server)
    }

    #[tokio::test]
    async fn handles_vlm_image_translation() {
        let (state, server) = mock_state(
            r#"{"title":"安全出口","translated_summary":"紧急出口在右侧通道","blocks":[{"source_text":"EMERGENCY EXIT","translated_text":"安全出口"}]}"#,
        )
        .await;
        let response = handle(
            State(state),
            Json(VisionTranslateRequest {
                source_lang: "en".into(),
                target_lang: "zh".into(),
                image_data_url: Some("data:image/jpeg;base64,/9j/4AAQ".into()),
                ocr_blocks: Vec::new(),
                context_hint: Some("Wall sign".into()),
            }),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["mode_used"], "vlm_image");
        assert_eq!(body["title"], "安全出口");
        assert_eq!(body["translated_summary"], "紧急出口在右侧通道");
        assert_eq!(
            body["blocks"],
            json!([{"source_text": "EMERGENCY EXIT", "translated_text": "安全出口"}])
        );
        server.abort();
    }

    #[tokio::test]
    async fn handles_ocr_blocks_translation_preserving_bbox() {
        let (state, server) = mock_state(
            r#"{"title":"禁止拍照","translated_summary":"展厅内禁止闪光灯拍照","translations":["禁止拍照","请关闭闪光灯"]}"#,
        )
        .await;
        let bbox = NormalizedRect {
            x: 0.12,
            y: 0.25,
            width: 0.5,
            height: 0.14,
        };
        let response = handle(
            State(state),
            Json(VisionTranslateRequest {
                source_lang: "en".into(),
                target_lang: "zh".into(),
                image_data_url: None,
                ocr_blocks: vec![
                    VisionSourceBlock {
                        text: "NO PHOTOS".into(),
                        bbox: Some(bbox),
                    },
                    VisionSourceBlock {
                        text: "NO FLASH".into(),
                        bbox: None,
                    },
                ],
                context_hint: None,
            }),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["mode_used"], "ocr_text_mt");
        assert_eq!(
            body["blocks"],
            json!([
                {
                    "source_text": "NO PHOTOS",
                    "translated_text": "禁止拍照",
                    "bbox": {"x": 0.12, "y": 0.25, "width": 0.5, "height": 0.14}
                },
                {"source_text": "NO FLASH", "translated_text": "请关闭闪光灯"}
            ])
        );
        server.abort();
    }
}
