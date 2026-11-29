use std::mem::take;

/// Builds Server-Sent Events messages from lines. A blank line ends a message: (event, data).
#[derive(Default)]
pub struct Sse {
    event: String,
    data: String,
}

impl Sse {
    pub fn line(&mut self, line: &str) -> Option<(String, String)> {
        if line.is_empty() {
            let done = !self.event.is_empty() || !self.data.is_empty();
            return done.then(|| (take(&mut self.event), take(&mut self.data)));
        }
        if let Some(v) = line.strip_prefix("event:") {
            self.event = v.trim_start().into();
        } else if let Some(v) = line.strip_prefix("data:") {
            if !self.data.is_empty() {
                self.data.push('\n');
            }
            self.data += v.trim_start();
        }
        None // comments (":") and other fields are ignored
    }
}

#[cfg(test)]
mod tests {
    use super::Sse;

    #[test]
    fn builds_messages_from_lines() {
        let mut sse = Sse::default();
        assert_eq!(sse.line(": comment"), None);
        assert_eq!(sse.line("event: devices"), None);
        assert_eq!(sse.line("data: a"), None);
        assert_eq!(sse.line("data: b"), None);
        assert_eq!(sse.line(""), Some(("devices".into(), "a\nb".into())));
        assert_eq!(sse.line(""), None);
    }
}
