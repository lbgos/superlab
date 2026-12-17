//! The request supplies neither a URL nor a free-form service payload.
use super::*;
use crate::ApiError;
use serde_json::json;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Call {
    entity_id: String,
    service: String,
    data: Value,
}

fn valid(e: &Entity, call: &Call) -> bool {
    if e.disabled || e.state == "unavailable" {
        return false;
    }
    let Some(data) = call.data.as_object() else { return false };
    let a = &e.attributes;
    let number = |key: &str, min: &str, max: &str, step: &str| {
        let Some(value) = data.get(key).and_then(Value::as_f64) else { return false };
        let (Some(lo), Some(hi)) = (a[min].as_f64(), a[max].as_f64()) else { return false };
        data.len() == 1
            && (lo..=hi).contains(&value)
            && a[step].as_f64().is_none_or(|step| {
                let ticks = (value - lo) / step;
                step > 0. && (ticks - ticks.round()).abs() < 1e-6
            })
    };
    let option = |key: &str, list: &str| {
        data.len() == 1
            && data
                .get(key)
                .is_some_and(|v| v.is_string() && a[list].as_array().is_some_and(|choices| choices.contains(v)))
    };
    match (e.domain(), call.service.as_str()) {
        ("switch", "turn_on" | "turn_off") | ("light", "turn_off") | ("scene", "turn_on") | ("button", "press") => {
            data.is_empty()
        }
        ("light", "turn_on") => {
            data.is_empty()
                || data.len() == 1 && data.get("brightness").and_then(Value::as_u64).is_some_and(|v| v <= 255)
        }
        // Without a positive numeric step we cannot validate the supported increments.
        ("number", "set_value") => a["step"].is_number() && number("value", "min", "max", "step"),
        ("select", "select_option") => option("option", "options"),
        ("climate", "set_temperature") => number("temperature", "min_temp", "max_temp", "target_temp_step"),
        ("climate", "set_hvac_mode") => option("hvac_mode", "hvac_modes"),
        _ => false,
    }
}

pub(super) async fn call(
    Extension(home): Extension<Arc<Home>>,
    Json(mut call): Json<Call>,
) -> Result<StatusCode, ApiError> {
    tokio::task::spawn_blocking(move || {
        let _guard =
            home.busy.try_lock().map_err(|_| ApiError::new(StatusCode::TOO_MANY_REQUESTS, "Home Assistant busy"))?;
        let path = {
            let s = home.state();
            let Some(e) = s
                .entities
                .get(&call.entity_id)
                .filter(|e| s.live && !(e.wire_bytes > ROW_BUDGET && s.over_budget()) && valid(e, &call))
            else {
                return Err(ApiError::bad_request("control unavailable"));
            };
            format!("services/{}/{}", e.domain(), call.service)
        };
        call.data["entity_id"] = json!(call.entity_id);
        home.config
            .request(&path, Some(call.data))
            .map_err(|_| ApiError::new(StatusCode::BAD_GATEWAY, "Home Assistant refused control"))?;
        // The service response is not an acknowledgement of the state change.
        Ok(StatusCode::NO_CONTENT)
    })
    .await
    .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "control failed"))?
}
