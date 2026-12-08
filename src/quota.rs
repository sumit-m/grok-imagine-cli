//! Subscription quota and media capacity estimates, translated from grokcli's
//! `quota.py`. The xAI REST API has no usage endpoint for OAuth subscription
//! access; the quota surface is the proxy the official Grok CLI talks to.

use serde_json::{json, Value};

use crate::auth::store::Store;
use crate::client::GrokClient;
use crate::errors::{Error, Result};
use crate::models::{MAX_REFERENCE_IMAGES, VIDEO_DURATION_MAX, VIDEO_DURATION_MIN};

pub const BILLING_URL: &str = "https://cli-chat-proxy.grok.com/v1/billing?format=credits";
/// Mirrors the official Grok CLI's version gate.
pub const CLIENT_VERSION: &str = "0.2.118";
/// Empirical weekly unified-credits pool (USD) for SuperGrok, calibrated
/// against grok-imagine-video-1.5 and grok-imagine-image-2.0.
pub const WEEKLY_POOL_USD: f64 = 48.0;
const VIDEO_USD_PER_SECOND: [(&str, f64); 3] = [("720p", 0.14), ("1080p", 0.25), ("480p", 0.08)];
const VIDEO_INPUT_IMAGE_USD: f64 = 0.01;
const IMAGE_USD_PER_OUTPUT: f64 = 0.05;

fn video_rate(resolution: &str) -> Option<f64> {
    VIDEO_USD_PER_SECOND
        .iter()
        .find(|(r, _)| *r == resolution)
        .map(|(_, rate)| *rate)
}

/// Estimated USD of `images` generated images.
pub fn image_cost(images: usize) -> f64 {
    images as f64 * IMAGE_USD_PER_OUTPUT
}

/// Estimated USD of `seconds` of video at `resolution` made from
/// `input_images` images; none for a resolution without a rate.
pub fn video_cost(seconds: f64, resolution: &str, input_images: usize) -> Option<f64> {
    Some(seconds * video_rate(resolution)? + input_images as f64 * VIDEO_INPUT_IMAGE_USD)
}

/// The rate's resolution for a video whose shorter side is `pixels`.
pub fn resolution_for(pixels: usize) -> &'static str {
    match pixels {
        p if p >= 1080 => "1080p",
        p if p >= 720 => "720p",
        _ => "480p",
    }
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn round1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

/// Python's `%g`-style number: no trailing zeros.
fn g(value: f64) -> String {
    let text = format!("{value}");
    text.strip_suffix(".0").map(str::to_string).unwrap_or(text)
}

pub fn fetch_billing(client: &GrokClient, user_id: &str) -> Result<Value> {
    let mut headers = vec![(
        "x-grok-client-version".to_string(),
        CLIENT_VERSION.to_string(),
    )];
    if !user_id.is_empty() {
        headers.push(("x-userid".into(), user_id.into()));
    }
    let data = client.request_json("GET", BILLING_URL, None, &headers)?;
    match data.get("config") {
        Some(config @ Value::Object(_)) => Ok(config.clone()),
        _ => Err(Error::general(
            "Unexpected billing response: no config object.",
        )),
    }
}

pub fn build_capacity_estimates(remaining_percent: f64, pool_usd: f64) -> Value {
    let rem_pct = remaining_percent.clamp(0.0, 100.0);
    let rem_usd = pool_usd * (rem_pct / 100.0);
    let mut video = serde_json::Map::new();
    for (res, rate) in VIDEO_USD_PER_SECOND {
        let pct_per_s = 100.0 * rate / pool_usd;
        let weekly_s = ((pool_usd + 1e-9) / rate).floor() as u64;
        let rem_s = ((rem_usd + 1e-9) / rate).floor() as u64;
        video.insert(
            res.into(),
            json!({
                "usd_per_second": rate,
                "percent_per_second": round2(pct_per_s),
                "percent_per_5s": round2(pct_per_s * 5.0),
                "percent_per_10s": round2(pct_per_s * 10.0),
                "weekly_seconds": weekly_s,
                "remaining_seconds": rem_s,
                "remaining_clips_5s": rem_s / 5,
                "remaining_clips_10s": rem_s / 10,
            }),
        );
    }
    json!({
        "weekly_pool_usd": pool_usd,
        "remaining_usd": round2(rem_usd),
        "video_model": "grok-imagine-video-1.5",
        "video": video,
        "image_model": "grok-imagine-image-2.0",
        "image": {
            "usd_per_image": IMAGE_USD_PER_OUTPUT,
            "percent_per_image": round2(100.0 * IMAGE_USD_PER_OUTPUT / pool_usd),
            "weekly_images": ((pool_usd + 1e-9) / IMAGE_USD_PER_OUTPUT).floor() as u64,
            "remaining_images": ((rem_usd + 1e-9) / IMAGE_USD_PER_OUTPUT).floor() as u64,
        },
    })
}

pub fn estimate_video_job(
    duration: u32,
    resolution: &str,
    count: u32,
    input_images: usize,
    remaining_percent: Option<f64>,
) -> Result<Value> {
    let rate = video_rate(resolution).ok_or_else(|| {
        Error::usage(format!("Unsupported video resolution {resolution:?}."))
            .hint("Valid resolutions: 1080p, 480p, 720p")
    })?;
    if !(VIDEO_DURATION_MIN..=VIDEO_DURATION_MAX).contains(&duration) {
        return Err(Error::usage(format!(
            "Video duration {duration}s is out of range ({VIDEO_DURATION_MIN}-{VIDEO_DURATION_MAX}s)."
        )));
    }
    if count < 1 {
        return Err(Error::usage("Clip count (--count) must be at least 1."));
    }
    if input_images > MAX_REFERENCE_IMAGES + 1 {
        return Err(Error::usage(format!(
            "Input image count must be between 0 and {}.",
            MAX_REFERENCE_IMAGES + 1
        )));
    }
    let per_clip = f64::from(duration) * rate + input_images as f64 * VIDEO_INPUT_IMAGE_USD;
    let total = per_clip * f64::from(count);
    let est_pct = 100.0 * total / WEEKLY_POOL_USD;
    let mut result = json!({
        "model": "grok-imagine-video-1.5",
        "resolution": resolution,
        "duration": duration,
        "count": count,
        "input_images": input_images,
        "total_seconds": duration * count,
        "usd_cost": round2(total),
        "estimated_percent": round2(est_pct),
    });
    if let Some(remaining) = remaining_percent {
        let after = round2(remaining - est_pct);
        result["remaining_before_percent"] = round2(remaining).into();
        result["remaining_after_percent"] = after.max(0.0).into();
        result["fits_remaining"] = (after >= 0.0).into();
    }
    Ok(result)
}

fn period_type(raw: &str) -> &'static str {
    match raw {
        "USAGE_PERIOD_TYPE_WEEKLY" => "weekly",
        "USAGE_PERIOD_TYPE_MONTHLY" => "monthly",
        "USAGE_PERIOD_TYPE_DAILY" => "daily",
        _ => "unknown",
    }
}

fn num(value: Option<&Value>) -> Option<f64> {
    value.filter(|v| !v.is_boolean()).and_then(Value::as_f64)
}

/// A billing `config` flattened into a stable summary: the unified-credits
/// view first, the legacy monthly credits only when those fields are absent.
pub fn normalize(config: &Value) -> Result<Value> {
    let period = config.get("currentPeriod").filter(|p| p.is_object());
    let used_pct = num(config.get("creditUsagePercent"))
        .or(Some(0.0).filter(|_| config.get("creditUsagePercent").is_none()));
    if let (Some(kind), Some(used)) = (
        period.and_then(|p| p.get("type")).and_then(Value::as_str),
        used_pct,
    ) {
        let used = used.clamp(0.0, 100.0);
        let rem = round2(100.0 - used);
        let products: Vec<Value> = config
            .get("productUsage")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter(|item| item.get("product").is_some_and(|p| !p.is_null()))
                    .map(|item| json!({"name": item["product"].as_str().unwrap_or_default(), "used_percent": num(item.get("usagePercent"))}))
                    .collect()
            })
            .unwrap_or_default();
        let period = period.expect("checked above");
        return Ok(json!({
            "source": "credits",
            "period": {"type": period_type(kind), "start": period.get("start"), "end": period.get("end")},
            "used_percent": round2(used),
            "remaining_percent": rem,
            "resets_at": period.get("end"),
            "products": products,
            "estimates": build_capacity_estimates(rem, WEEKLY_POOL_USD),
        }));
    }
    let limit = num(config.pointer("/monthlyLimit/val"));
    let used_credits = num(config.pointer("/used/val"));
    if limit.is_some() || used_credits.is_some() {
        let limit = limit.unwrap_or(0.0);
        let used_credits = used_credits.unwrap_or(0.0);
        let total = limit.max(used_credits);
        let rem_pct = if total > 0.0 {
            round1(100.0 * (total - used_credits) / total)
        } else {
            0.0
        };
        return Ok(json!({
            "source": "legacy",
            "period": {"type": "monthly", "start": null, "end": config.get("billingPeriodEnd")},
            "used": used_credits,
            "limit": limit,
            "remaining": round1(total - used_credits),
            "used_percent": if total > 0.0 { Some(round1(100.0 * used_credits / total)) } else { None },
            "remaining_percent": rem_pct,
            "resets_at": config.get("billingPeriodEnd"),
            "products": [],
            "estimates": build_capacity_estimates(rem_pct, WEEKLY_POOL_USD),
        }));
    }
    Err(Error::general(
        "Unexpected billing response: no recognizable usage fields.",
    ))
}

fn fmt_time(iso: Option<&Value>) -> String {
    let Some(text) = iso.and_then(Value::as_str).filter(|t| !t.is_empty()) else {
        return String::new();
    };
    match humantime::parse_rfc3339_weak(&text.replace("+00:00", "Z")) {
        Ok(at) => {
            let stamp = humantime::format_rfc3339_seconds(at).to_string();
            format!("{} {} UTC", &stamp[..10], &stamp[11..16])
        }
        Err(_) => text.to_string(),
    }
}

fn format_estimates(estimates: &Value) -> Vec<String> {
    let Some(video) = estimates.get("video").filter(|v| v.is_object()) else {
        return Vec::new();
    };
    let mut lines =
        vec!["Estimated remaining capacity (grok-imagine-video-1.5 / image-2.0):".to_string()];
    for (res, label) in [
        ("720p", "video 720p "),
        ("1080p", "video 1080p"),
        ("480p", "video 480p "),
    ] {
        if let Some(spec) = video.get(res) {
            lines.push(format!(
                "  {label}: ~{}s left (~{}x5s or ~{}x10s · ~{}%/s, ~{}s/week)",
                spec["remaining_seconds"],
                spec["remaining_clips_5s"],
                spec["remaining_clips_10s"],
                g(spec["percent_per_second"].as_f64().unwrap_or(0.0)),
                spec["weekly_seconds"]
            ));
        }
    }
    if let Some(image) = estimates.get("image") {
        lines.push(format!(
            "  image 2.0  : ~{} images left (~{}%/img, ~{}/week)",
            image["remaining_images"],
            g(image["percent_per_image"].as_f64().unwrap_or(0.0)),
            image["weekly_images"]
        ));
    }
    lines
}

fn format_job_estimate(job: &Value) -> String {
    let refs = match job["input_images"].as_u64() {
        Some(n) if n > 0 => format!(" + {n} ref(s)"),
        _ => String::new(),
    };
    let mut head = format!(
        "Job estimate ({}x{}s @ {}{refs}): ~{}% of weekly quota (${:.2})",
        job["count"],
        job["duration"],
        job["resolution"].as_str().unwrap_or_default(),
        g(job["estimated_percent"].as_f64().unwrap_or(0.0)),
        job["usd_cost"].as_f64().unwrap_or(0.0)
    );
    if let Some(after) = job.get("remaining_after_percent").and_then(Value::as_f64) {
        let status = if job["fits_remaining"] == Value::Bool(true) {
            "fits"
        } else {
            "EXCEEDS remaining quota"
        };
        head.push_str(&format!(" -> ~{}% left ({status})", g(after)));
    }
    head
}

pub fn format_text(summary: &Value) -> String {
    let mut lines = Vec::new();
    if summary["source"] == "credits" {
        let label = match summary["period"]["type"].as_str() {
            Some("weekly") => "Weekly",
            Some("monthly") => "Monthly",
            Some("daily") => "Daily",
            _ => "Current-period",
        };
        let mut head = format!(
            "{label} quota: {}% used ({}% left)",
            g(summary["used_percent"].as_f64().unwrap_or(0.0)),
            g(summary["remaining_percent"].as_f64().unwrap_or(0.0))
        );
        let reset = fmt_time(summary.get("resets_at"));
        if !reset.is_empty() {
            head.push_str(&format!(" · resets {reset}"));
        }
        lines.push(head);
        for product in summary["products"].as_array().into_iter().flatten() {
            let suffix = product["used_percent"]
                .as_f64()
                .map(|p| format!("  {}% used", g(p)))
                .unwrap_or_default();
            lines.push(format!(
                "  {}{suffix}",
                product["name"].as_str().unwrap_or_default()
            ));
        }
    } else {
        let mut head = "Monthly credits: ".to_string();
        if let Some(used) = summary["used_percent"].as_f64() {
            head.push_str(&format!(
                "{}% used ({}% left) · ",
                g(used),
                g(summary["remaining_percent"].as_f64().unwrap_or(0.0))
            ));
        }
        head.push_str(&format!(
            "{} / {} credits used",
            g(summary["used"].as_f64().unwrap_or(0.0)),
            g(summary["limit"].as_f64().unwrap_or(0.0))
        ));
        let reset = fmt_time(summary.get("resets_at"));
        if !reset.is_empty() {
            head.push_str(&format!(" · resets {reset}"));
        }
        lines.push(head);
    }
    lines.extend(format_estimates(&summary["estimates"]));
    if summary.get("job_estimate").is_some_and(Value::is_object) {
        lines.push(format_job_estimate(&summary["job_estimate"]));
    }
    lines.join("\n")
}

pub struct JobEstimate {
    pub duration: u32,
    pub resolution: String,
    pub count: u32,
    pub input_images: usize,
}

pub fn run_quota(client: &GrokClient, job: Option<JobEstimate>) -> Result<Value> {
    let user_id = Store::new(client.settings)
        .load()?
        .map(|state| state.account.user_id.trim().to_string())
        .unwrap_or_default();
    let mut summary = normalize(&fetch_billing(client, &user_id)?)?;
    if let Some(job) = job {
        summary["job_estimate"] = estimate_video_job(
            job.duration,
            &job.resolution,
            job.count,
            job.input_images,
            summary["remaining_percent"].as_f64(),
        )?;
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jobs_cost_what_they_made_at_the_quota_rates() {
        assert!((image_cost(4) - 0.2).abs() < 1e-9);
        let clip = video_cost(6.0, "720p", 1).unwrap();
        assert!((clip - 0.85).abs() < 1e-9, "{clip}");
        assert!(video_cost(6.0, "4k", 0).is_none());
        assert_eq!(resolution_for(720), "720p");
        assert_eq!(resolution_for(1080), "1080p");
        assert_eq!(resolution_for(480), "480p");
    }

    #[test]
    fn the_credits_view_normalises_and_formats() {
        let config = json!({
            "currentPeriod": {"type": "USAGE_PERIOD_TYPE_WEEKLY", "start": "2026-11-15T03:45:19.304+00:00", "end": "2026-11-22T03:45:19.304+00:00"},
            "creditUsagePercent": 9.0,
            "productUsage": [{"product": "GrokImagine", "usagePercent": 7.0}, {"product": "Api", "usagePercent": 1.0}],
        });
        let summary = normalize(&config).unwrap();
        assert_eq!(summary["remaining_percent"], 91.0);
        assert_eq!(summary["estimates"]["image"]["remaining_images"], 873);
        let text = format_text(&summary);
        assert!(text.starts_with("Weekly quota: 9% used (91% left) · resets 2026-11-22 03:45 UTC\n  GrokImagine  7% used\n  Api  1% used"));
        assert!(text.contains("  image 2.0  : ~873 images left (~0.1%/img, ~960/week)"));
    }

    #[test]
    fn legacy_credits_and_job_estimates() {
        let summary =
            normalize(&json!({"monthlyLimit": {"val": 100}, "used": {"val": 25}})).unwrap();
        assert_eq!(summary["remaining_percent"], 75.0);
        assert!(format_text(&summary)
            .starts_with("Monthly credits: 25% used (75% left) · 25 / 100 credits used"));
        let job = estimate_video_job(10, "1080p", 2, 1, Some(50.0)).unwrap();
        assert_eq!(job["usd_cost"], 5.02);
        assert_eq!(job["fits_remaining"], true);
        assert!(format_job_estimate(&job).starts_with(
            "Job estimate (2x10s @ 1080p + 1 ref(s)): ~10.46% of weekly quota ($5.02)"
        ));
        assert!(estimate_video_job(10, "4k", 1, 0, None).is_err());
        assert!(normalize(&json!({})).is_err());
    }
}
