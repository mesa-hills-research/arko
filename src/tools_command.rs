//! The tool mode of a live session and its current conversation.

use crate::agents;
use crate::code_mode::Tools;
use crate::harness::{Conversation, Harness};
use crate::remote::Source;
use crate::session::Mode;
use arko_workflows::prelude::Restart;

impl Harness {
    pub(crate) fn publish_tools(&self) {
        let tools = (self.settings.mode == Mode::Agent).then_some(self.settings.tools);
        *crate::lock(&self.gauges.tools) = tools;
    }

    pub(crate) fn tools_command(&mut self, argument: &str, source: Source) {
        let before = (self.settings.tools, self.settings.tools_run);
        let result = match argument {
            "" => Ok(self.tools_line()),
            arg => match Tools::parse(arg) {
                Some(tools) => self.change_tools(tools),
                None => Err("Use /tools classic, /tools both or /tools code.".into()),
            },
        };
        self.setting_reply(
            result,
            source,
            before != (self.settings.tools, self.settings.tools_run),
        );
    }

    fn tools_line(&self) -> String {
        let setting = self.settings.tools.name();
        let line = format!("Session tools are {setting}.");
        if self.settings.mode == Mode::Chat {
            return format!("{line} Chat has no tools.");
        }
        let Some(result) = self.conversation_result() else {
            return line;
        };
        let config = &result.info().agent_config;
        if config.tool_config.chat {
            return line;
        }
        let current = agents::tools_of(config);
        if current == self.settings.tools {
            return line;
        }
        let next = if self.settings.tools_run == Some(result.agent_run_id) {
            "It switches on the next message.".to_string()
        } else if config.runs_in_antigravity() {
            "Start a new conversation to use the session's tools (/new).".to_string()
        } else {
            format!("Use /tools {setting} to switch it.")
        };
        format!("{line} This conversation uses {}. {next}", current.name())
    }

    fn change_tools(&mut self, tools: Tools) -> Result<String, String> {
        if tools.offers_code() && !cfg!(feature = "code-mode") {
            return Err("This build of Arko has no code mode.".into());
        }
        if self.settings.mode == Mode::Chat {
            return Err("Chat has no tools to change.".into());
        }
        if self.feed.activity().working {
            return Err("Change tools after the turn ends.".into());
        }
        let mut switch_run = None;
        let mut cost = false;
        if let Some(result) = self.conversation_result() {
            let current = &result.info().agent_config;
            if current.tool_config.chat {
                // The next message already switches from Chat to Agent.
                cost = tools != self.settings.tools;
            } else if agents::tools_of(current) != tools {
                if current.runs_in_antigravity() {
                    return Err("Antigravity can't change tools and keep the whole conversation. Use /new, then /tools.".into());
                }
                if matches!(&self.conversation, Conversation::Stopped(run) if run.restart != Restart::Continue)
                {
                    return Err("Resume the stopped turn before changing tools.".into());
                }
                switch_run = Some(result.agent_run_id);
                cost = true;
            }
        }
        if self.settings.tools == tools && self.settings.tools_run == switch_run {
            return Ok(self.tools_line());
        }
        let mut settings = self.settings.clone();
        let new_workers = settings.tools != tools && self.crew.is_some();
        settings.tools = tools;
        settings.tools_run = switch_run;
        self.session
            .save_settings(&settings)
            .map_err(|error| format!("Couldn't save the session's settings ({error})."))?;
        self.settings = settings;
        agents::set_tools(&mut self.main_config, tools);
        agents::set_tools(&mut self.worker_config, tools);
        self.main_reconfigured = true;
        self.start_new_workers();
        self.publish_tools();
        let mut line = format!("Session tools set to {}.", tools.name());
        if cost {
            line.push_str(
                " The next message reads the whole conversation again without the prompt cache.",
            );
        }
        if new_workers {
            line.push_str(" New workers get the new tools. Existing workers keep theirs.");
        }
        Ok(line)
    }
}
