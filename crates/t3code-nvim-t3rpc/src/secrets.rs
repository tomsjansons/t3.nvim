//! Secret requests over the RPC: read a card (`orchestration.getTurnItem`) and answer it
//! (`secrets.answerRequest`), as T3's own card does.
use crate::{Rpc, RpcError, R};
use serde_json::{json, Map, Value};
use std::time::Duration;
use t3code_nvim_proto::secret::{SecretAnswer, SecretCard, SecretField};

/// `orchestration.getTurnItem`.
pub const GET_TURN_ITEM: &str = "orchestration.getTurnItem";
/// `secrets.answerRequest`.
pub const ANSWER: &str = "secrets.answerRequest";

/// Read the card `item_id` of `thread_id`.
pub fn card(rpc: &Rpc, thread_id: &str, item_id: &str, timeout: Duration) -> R<SecretCard> {
    let v = rpc.call(GET_TURN_ITEM, json!({"threadId": thread_id, "itemId": item_id}), timeout)?;
    match v.get("item") {
        Some(item) if !item.is_null() => card_of(item, thread_id, item_id),
        _ => Err(RpcError::Failed {
            tag: "NotFound".into(),
            reason: Some("not_found".into()),
            message: reason_message("not_found").unwrap_or_default().into(),
        }),
    }
}

/// A turn item as a card; anything but a `secret_request` is refused.
pub fn card_of(item: &Value, thread_id: &str, item_id: &str) -> R<SecretCard> {
    let s = |k: &str| item.get(k).and_then(Value::as_str).map(String::from);
    if s("type").as_deref() != Some("secret_request") {
        return Err(RpcError::Failed {
            tag: "NotASecret".into(),
            reason: None,
            message: "that item is not a secret request".into(),
        });
    }
    let fields = item
        .get("fields")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|f| {
                    let name = f.get("name")?.as_str()?.to_string();
                    let label = f.get("label").and_then(Value::as_str).unwrap_or(&name).to_string();
                    Some(SecretField {
                        name,
                        label,
                        placeholder: f.get("placeholder").and_then(Value::as_str).map(String::from),
                        // hidden unless the agent said otherwise (T3's card does the same)
                        secret: f.get("secret").and_then(Value::as_bool).unwrap_or(true),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(SecretCard {
        item_id: s("id").unwrap_or_else(|| item_id.to_string()),
        thread_id: thread_id.to_string(),
        label: s("label").or_else(|| s("title")).unwrap_or_else(|| "a secret".into()),
        reason: s("reason").unwrap_or_default(),
        url: s("url").filter(|u| u.starts_with("https://") || u.starts_with("http://")),
        placeholder: s("placeholder"),
        delivery: s("delivery"),
        fields,
        status: s("secretStatus").unwrap_or_else(|| "pending".into()),
    })
}

/// The `answer` member `secrets.answerRequest` takes.
pub fn answer_payload(answer: &SecretAnswer) -> Value {
    match answer {
        SecretAnswer::Decline => json!({"type": "decline"}),
        SecretAnswer::Save { secret: Some(s), .. } => json!({"type": "save", "secret": s.expose().trim()}),
        SecretAnswer::Save { values, .. } => {
            let m: Map<String, Value> =
                values.iter().flatten().map(|(k, v)| (k.clone(), Value::from(v.expose().trim()))).collect();
            json!({"type": "save", "values": m})
        }
    }
}

/// Answer the card `item_id` of `thread_id`.
pub fn answer(rpc: &Rpc, thread_id: &str, item_id: &str, answer: &SecretAnswer, timeout: Duration) -> R<()> {
    if let Some(p) = answer.problem() {
        return Err(RpcError::Failed { tag: "BadAnswer".into(), reason: None, message: p.into() });
    }
    let payload = json!({"threadId": thread_id, "turnItemId": item_id, "answer": answer_payload(answer)});
    rpc.call(ANSWER, payload, timeout).map(|_| ())
}

/// T3's text for a `SecretRequestError` reason (its error carries the reason only).
pub fn reason_message(reason: &str) -> Option<&'static str> {
    Some(match reason {
        "load_failed" => "Could not load the secret request.",
        "not_found" => "This secret request no longer exists.",
        "already_answered" => "This secret request was already answered.",
        "fields_mismatch" => "This request asks for different values. Update t3code-nvim and try again.",
        "agent_stopped" => "The agent that asked has stopped, so this secret can't be used.",
        "store_failed" => "Could not store the secret.",
        "reference_unreadable" => "Could not read the secret from the secret provider.",
        "record_failed" => "Saved the secret, but could not update the request.",
        "invalid_ref" => "That secretRef is not valid.",
        "read_failed" => "Could not read the secret.",
        "consume_failed" => "Could not use that secretRef. Try again.",
        _ => return None,
    })
}
