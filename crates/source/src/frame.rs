//! Phoenix Channels v2 frames: `[join_ref, ref, topic, event, payload]`.
//! The same frame is one websocket text message, or one line on stdio.

use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub join_ref: Option<String>,
    pub r#ref: Option<String>,
    pub topic: String,
    pub event: String,
    pub payload: Value,
}

impl Frame {
    pub fn new(join_ref: Option<&str>, r#ref: Option<&str>, topic: &str, event: &str, payload: Value) -> Self {
        Frame { join_ref: join_ref.map(String::from), r#ref: r#ref.map(String::from), topic: topic.into(), event: event.into(), payload }
    }

    pub fn encode(&self) -> String {
        json!([self.join_ref, self.r#ref, self.topic, self.event, self.payload]).to_string()
    }

    pub fn decode(s: &str) -> Result<Frame, String> {
        let v: Value = serde_json::from_str(s.trim()).map_err(|e| format!("not JSON: {e}"))?;
        let Value::Array(a) = v else { return Err("not a v2 frame (want a 5-element array)".into()) };
        if a.len() != 5 {
            return Err(format!("not a v2 frame ({} elements, want 5)", a.len()));
        }
        let opt = |v: &Value| match v {
            Value::Null => Ok(None),
            Value::String(s) => Ok(Some(s.clone())),
            Value::Number(n) => Ok(Some(n.to_string())),
            other => Err(format!("ref {other} isn't a string")),
        };
        let text = |v: &Value, what: &str| v.as_str().map(String::from).ok_or_else(|| format!("{what} isn't a string"));
        Ok(Frame { join_ref: opt(&a[0])?, r#ref: opt(&a[1])?, topic: text(&a[2], "topic")?, event: text(&a[3], "event")?, payload: a[4].clone() })
    }

    /// A `phx_reply`: (status, response).
    pub fn reply(&self) -> Option<(&str, &Value)> {
        (self.event == "phx_reply").then(|| (self.payload.get("status").and_then(Value::as_str).unwrap_or(""), self.payload.get("response").unwrap_or(&Value::Null)))
    }

    /// A reply to `to` (for servers and fakes).
    pub fn reply_to(to: &Frame, status: &str, response: Value) -> Frame {
        Frame {
            join_ref: to.join_ref.clone(),
            r#ref: to.r#ref.clone(),
            topic: to.topic.clone(),
            event: "phx_reply".into(),
            payload: json!({"status": status, "response": response}),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let f = Frame::new(Some("1"), Some("2"), "fleet", "phx_join", json!({}));
        assert_eq!(f.encode(), r#"["1","2","fleet","phx_join",{}]"#);
        assert_eq!(Frame::decode(&f.encode()).unwrap(), f);
        let push = Frame::decode(r#"[null,null,"fleet","run",{"run":{}}]"#).unwrap();
        assert_eq!((push.join_ref, push.r#ref), (None, None));
        let r = Frame::decode(r#"["1",3,"fleet","phx_reply",{"status":"ok","response":{"a":1}}]"#).unwrap();
        assert_eq!(r.r#ref.as_deref(), Some("3"));
        assert_eq!(r.reply().unwrap().0, "ok");
        assert!(Frame::decode("[1,2]").is_err());
        assert!(Frame::decode("{}").is_err());
    }
}
