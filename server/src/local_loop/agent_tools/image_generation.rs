//! OpenAI GPT Image execution for the local runtime's GenerateImage tool.

use std::{io::Cursor, time::Duration};

use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};

use super::{
    run_generate_image_response, RunGenerateImageError, RunGenerateImageRequest,
    RunGenerateImageResponse, RunGenerateImageSuccess,
};
use crate::{network::NetworkClients, store::Store, Error, Result};

const MAX_RESPONSE_BYTES: usize = 24 * 1024 * 1024;
const MAX_REFERENCE_IMAGES: usize = 16;
const MAX_IMAGE_DIMENSION: u32 = 4_096;
const MAX_DECODER_ALLOCATION: u64 = 128 * 1024 * 1024;

struct ValidatedImage {
    bytes: Vec<u8>,
    format: image::ImageFormat,
}

pub(super) async fn execute(
    store: &Store,
    request: RunGenerateImageRequest,
) -> Result<RunGenerateImageResponse> {
    let prompt = request.description.trim();
    if prompt.is_empty() {
        return Err(Error::Protocol("image generation prompt is empty".into()));
    }
    if request.reference_images.len() > MAX_REFERENCE_IMAGES {
        return Err(Error::Protocol(format!(
            "GPT Image accepts at most {MAX_REFERENCE_IMAGES} reference images"
        )));
    }
    let references = request
        .reference_images
        .iter()
        .enumerate()
        .map(|(index, reference)| {
            let label = format!("reference image {}", index + 1);
            let bytes = STANDARD
                .decode(&reference.data)
                .map_err(|_| Error::Protocol(format!("{label} was not valid base64")))?;
            validate_image(bytes, &label).map_err(Error::Protocol)
        })
        .collect::<Result<Vec<_>>>()?;
    let size = image_size(request.aspect_ratio.as_deref())?;

    let settings = store.image_generation_settings_secret().await?;
    if !settings.enabled() {
        return Err(Error::Protocol("image generation is not configured".into()));
    }
    let operation = if references.is_empty() {
        "generations"
    } else {
        "edits"
    };
    let endpoint = format!(
        "{}/{}{}",
        settings.base_url,
        if settings.base_url.ends_with("/v1") {
            "images/"
        } else {
            "v1/images/"
        },
        operation
    );

    let client = NetworkClients::new(store.clone())
        .provider_client(Duration::from_secs(120))
        .await?;
    let request_builder = if references.is_empty() {
        let mut body = json!({
            "model": settings.model,
            "prompt": prompt,
            "n": 1,
        });
        if let Some(size) = size {
            body["size"] = json!(size);
        }
        client
            .post(endpoint)
            .bearer_auth(settings.api_key)
            .json(&body)
    } else {
        let mut form = reqwest::multipart::Form::new()
            .text("model", settings.model)
            .text("prompt", prompt.to_owned())
            .text("n", "1");
        if let Some(size) = size {
            form = form.text("size", size);
        }
        for (index, reference) in references.into_iter().enumerate() {
            let extension = match reference.format {
                image::ImageFormat::Png => "png",
                image::ImageFormat::Jpeg => "jpg",
                image::ImageFormat::WebP => "webp",
                image::ImageFormat::Gif => "gif",
                _ => unreachable!("reference image format was validated"),
            };
            let part = reqwest::multipart::Part::bytes(reference.bytes)
                .file_name(format!("reference-{}.{extension}", index + 1))
                .mime_str(reference.format.to_mime_type())
                .map_err(|_| {
                    Error::Protocol("reference image MIME type could not be constructed".into())
                })?;
            form = form.part("image[]", part);
        }
        client
            .post(endpoint)
            .bearer_auth(settings.api_key)
            .multipart(form)
    };
    let response = request_builder.send().await?;
    let status = response.status();
    let response_body = read_response(response).await?;
    if !status.is_success() {
        return Ok(provider_failure(status.as_u16(), &response_body));
    }
    let payload: Value = serde_json::from_slice(&response_body)
        .map_err(|error| Error::Provider(format!("invalid OpenAI image response: {error}")))?;
    let encoded = payload
        .get("data")
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .and_then(|item| item.get("b64_json"))
        .and_then(Value::as_str)
        .ok_or_else(|| {
            Error::Provider("OpenAI image response did not contain data[0].b64_json".into())
        })?;
    let bytes = STANDARD
        .decode(encoded)
        .map_err(|error| Error::Provider(format!("invalid image base64: {error}")))?;
    let image = validate_image(bytes, "OpenAI image response").map_err(Error::Provider)?;
    Ok(RunGenerateImageResponse {
        result: Some(run_generate_image_response::Result::Success(
            RunGenerateImageSuccess {
                image_data: encoded.to_owned(),
                mime_type: image.format.to_mime_type().into(),
            },
        )),
    })
}

fn validate_image(bytes: Vec<u8>, label: &str) -> std::result::Result<ValidatedImage, String> {
    let invalid = || {
        format!(
            "{label} was not a valid image within {MAX_IMAGE_DIMENSION}x{MAX_IMAGE_DIMENSION} dimensions and the 128 MiB decoder limit"
        )
    };
    let format = image::guess_format(&bytes).map_err(|_| invalid())?;
    if !matches!(
        format,
        image::ImageFormat::Png
            | image::ImageFormat::Jpeg
            | image::ImageFormat::WebP
            | image::ImageFormat::Gif
    ) {
        return Err(invalid());
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_IMAGE_DIMENSION);
    limits.max_alloc = Some(MAX_DECODER_ALLOCATION);
    let mut reader = image::ImageReader::new(Cursor::new(bytes.as_slice()))
        .with_guessed_format()
        .map_err(|_| invalid())?;
    reader.limits(limits);
    let decoded = reader.decode().map_err(|_| invalid())?;
    if decoded.width() > MAX_IMAGE_DIMENSION || decoded.height() > MAX_IMAGE_DIMENSION {
        return Err(invalid());
    }
    Ok(ValidatedImage { bytes, format })
}

async fn read_response(mut response: reqwest::Response) -> Result<Vec<u8>> {
    if response
        .content_length()
        .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
    {
        return Err(response_too_large());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if body.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
            return Err(response_too_large());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn response_too_large() -> Error {
    Error::Provider(format!(
        "OpenAI image response exceeds the {MAX_RESPONSE_BYTES}-byte limit"
    ))
}

fn provider_failure(status: u16, body: &[u8]) -> RunGenerateImageResponse {
    let payload: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let code = payload
        .get("error")
        .and_then(|error| error.get("code"))
        .and_then(Value::as_str);
    RunGenerateImageResponse {
        result: Some(run_generate_image_response::Result::Error(
            RunGenerateImageError {
                error: format!("OpenAI image generation failed with HTTP {status}"),
                model_restricted: false,
                provider_status_code: Some(i32::from(status)),
                content_safety_blocked: matches!(
                    code,
                    Some("content_policy_violation" | "moderation_blocked")
                ),
            },
        )),
    }
}

fn image_size(aspect_ratio: Option<&str>) -> Result<Option<&'static str>> {
    match aspect_ratio.unwrap_or_default().trim() {
        "" => Ok(None),
        "1:1" => Ok(Some("1024x1024")),
        // GPT Image 1's non-square presets preserve orientation, not the exact ratio.
        "4:3" | "16:9" => Ok(Some("1536x1024")),
        "3:4" | "9:16" => Ok(Some("1024x1536")),
        other => Err(Error::Protocol(format!(
            "unsupported image aspect ratio: {other}"
        ))),
    }
}
