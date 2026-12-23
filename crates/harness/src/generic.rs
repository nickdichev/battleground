//! Any program Battleground has no harness for, e.g. a plain shell.
//!
//! - Launch: argv as given; a prompt is typed in once the program is quiet.
//! - Status: only what the program reports itself with OSC 7501. A shell
//!   reports nothing, so its state stays unknown.
//! - Resume: none. herdr-core's `keep` brings a lost terminal back as a shell
//!   in its last folder, or runs the program's own OSC 7577 command.
//! - Mail: inbox only. Typed text would run as a shell command.

use crate::{Harness, Launch, LaunchRequest, MailPolicy};

pub struct Generic;

impl Harness for Generic {
    fn name(&self) -> &'static str {
        "generic"
    }

    fn runs(&self, _program: &str) -> bool {
        true
    }

    fn launch(&self, req: &LaunchRequest) -> Launch {
        Launch {
            argv: req.argv.clone(),
            env: Vec::new(),
            type_prompt: req.prompt.as_ref().map(|p| p.trim().to_string()).filter(|p| !p.is_empty()),
        }
    }

    fn mail(&self) -> MailPolicy {
        MailPolicy { inject: false, nudge: false, hooks: false }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HookContext, MailPoint};

    #[test]
    fn runs_argv_as_given_and_types_the_prompt() {
        let req = LaunchRequest {
            argv: vec!["zsh".into(), "-l".into()],
            prompt: Some(" make test ".into()),
            hook_command: Some("/bin/bgr hook claude".into()),
            trust_mail: true,
        };
        let l = Generic.launch(&req);
        assert_eq!(l.argv, req.argv);
        assert!(l.env.is_empty());
        assert_eq!(l.type_prompt.as_deref(), Some("make test"));
    }

    #[test]
    fn no_hooks_no_mail_typing() {
        let out = Generic.on_hook(&serde_json::json!({"hook_event_name": "Stop"}), &HookContext::default());
        assert_eq!(out, Default::default());
        assert!(Generic.hook_settings("x").is_none());
        assert!(Generic.mail_in_hook(&MailPoint::Stop, "hi").is_none());
        assert!(Generic.install_hooks(std::path::Path::new("/nonexistent/settings.json"), "x hook claude").is_err());
        let m = Generic.mail();
        assert!(!m.inject && !m.nudge && !m.hooks);
    }
}
