//! The tool mode of a live session and its current conversation.

use arko_workflows::prelude::Restart;

use crate::agents::{self, MAIN};
use crate::code_mode::Tools;
use crate::harness::{Conversation, Harness};
use crate::remote::{Level, Source, ToolsStatus};
use crate::session::Mode;

const NEW_FOR_AGY: &str = "Use /new to take the session's tools.";
const CACHE_COST: &str =
    "The next message reads the whole conversation again without the prompt cache.";
const AFTER_STOP: &str =
    "The stopped turn keeps its tools. The switch applies on the turn after it.";

impl Harness {
    pub(crate) fn publish_tools(&self) {
        let tools = (self.settings.mode == Mode::Agent && cfg!(feature = "code-mode"))
            .then(|| self.tools_status());
        *crate::lock(&self.gauges.tools) = tools;
    }

    fn tools_status(&self) -> ToolsStatus {
        let result = self.conversation_result();
        let config = result.map(|run| &run.info().agent_config);
        let current = config
            .filter(|config| !config.tool_config.chat)
            .map(agents::tools_of);
        let pending =
            result.and_then(|run| self.settings.tools_pending.get(&run.agent_run_id).copied());
        let mut status = ToolsStatus {
            session: self.settings.tools,
            current,
            pending: pending.filter(|mode| Some(*mode) != current),
            new_only: config.is_some_and(|config| config.runs_in_antigravity()),
            about: String::new(),
        };
        let mut about = match status.chosen() {
            Tools::Classic => "Calls tools one at a time.".to_string(),
            Tools::Both => "Adds run_code for calling tools from JavaScript.".to_string(),
            Tools::Code => "Uses run_code for files, the shell and search.".to_string(),
        };
        if status.new_only {
            if let Some(current) = current {
                about.push_str(&format!(
                    " This conversation keeps {}. {NEW_FOR_AGY}",
                    current.name()
                ));
            }
        } else if let Some(current) = current {
            if status.pending.is_some() {
                about.push_str(&format!(
                    " Currently {}. {}",
                    current.name(),
                    self.tools_timing()
                ));
            } else {
                about.push_str(" A change rereads the conversation without the prompt cache.");
            }
        }
        status.about = about;
        status
    }

    pub(crate) fn tools_command(&mut self, argument: &str, source: Source) {
        let result = match argument {
            "" => Ok((self.tools_line(), false)),
            arg => match Tools::parse(arg) {
                Some(tools) => self.change_tools(tools),
                None => Err("Use /tools classic, /tools both or /tools code.".into()),
            },
        };
        let changed = result.as_ref().is_ok_and(|(_, changed)| *changed);
        self.setting_reply(result.map(|(line, _)| line), source, changed);
    }

    fn tools_line(&self) -> String {
        let line = format!("Session tools are {}.", self.settings.tools.name());
        if self.settings.mode == Mode::Chat {
            return format!("{line} Chat has no tools.");
        }
        match self.tools_notice() {
            Some(notice) => format!("{line} {notice}"),
            None => line,
        }
    }

    /// A resumed conversation will use other tools than the session's default.
    pub(crate) fn tools_notice(&self) -> Option<String> {
        let result = self.conversation_result()?;
        let config = &result.info().agent_config;
        if self.settings.mode == Mode::Chat || config.tool_config.chat {
            return None;
        }
        let current = agents::tools_of(config);
        let default = self.settings.tools;
        let pending = self
            .settings
            .tools_pending
            .get(&result.agent_run_id)
            .copied();
        let next = if let Some(target) = pending.filter(|target| *target != current) {
            format!(
                "It will switch to {}. {}",
                target.name(),
                self.tools_timing()
            )
        } else if current == default {
            return None;
        } else if config.runs_in_antigravity() {
            NEW_FOR_AGY.to_string()
        } else if !result.info().reconfigured
            && !agents::compacts(config)
            && config.llm_config.model.provider == self.main_config.llm_config.model.provider
            && config.llm_config.model.id == self.main_config.llm_config.model.id
        {
            if self.tools_registration_waits() {
                format!(
                    "Once the workers finish, it takes {} at its next handover. Use /tools {} to switch before then.",
                    default.name(),
                    default.name()
                )
            } else {
                format!(
                    "It takes {} at its next handover, or with /tools {}.",
                    default.name(),
                    default.name()
                )
            }
        } else {
            format!("Use /tools {} to switch it.", default.name())
        };
        Some(format!("This conversation uses {}. {next}", current.name()))
    }

    fn tools_timing(&self) -> &'static str {
        if matches!(&self.conversation, Conversation::Stopped(run) if run.restart == Restart::Reopen)
        {
            AFTER_STOP
        } else {
            CACHE_COST
        }
    }

    fn change_tools(&mut self, tools: Tools) -> Result<(String, bool), String> {
        if tools.offers_code() && !cfg!(feature = "code-mode") {
            return Err("This build of Arko has no code mode.".into());
        }
        if self.settings.mode == Mode::Chat {
            return Err("Chat has no tools to change.".into());
        }
        if self.feed.activity().working {
            return Err("Change tools after the turn ends.".into());
        }
        let mut settings = self.settings.clone();
        let mut cost = false;
        let mut agy_keeps = None;
        if let Some(result) = self.conversation_result() {
            let config = &result.info().agent_config;
            let current = agents::tools_of(config);
            if config.tool_config.chat {
                // The next message already switches from Chat to Agent.
                cost = tools != settings.tools;
            } else if current == tools {
                settings.tools_pending.remove(&result.agent_run_id);
            } else if config.runs_in_antigravity() {
                agy_keeps = Some(current);
            } else {
                cost = settings.tools_pending.insert(result.agent_run_id, tools) != Some(tools);
            }
        }
        let default_changed = settings.tools != tools;
        let pending_changed = self.settings.tools_pending != settings.tools_pending;
        if !default_changed && !pending_changed {
            return Ok((self.tools_line(), false));
        }
        settings.tools = tools;
        self.session
            .save_settings(&settings)
            .map_err(|error| format!("Couldn't save the session's settings ({error})."))?;
        self.settings = settings;
        if default_changed {
            agents::set_tools(&mut self.main_config, tools);
            agents::set_tools(&mut self.worker_config, tools);
            self.main_reconfigured = true;
            self.start_new_workers();
        }
        self.publish_tools();
        self.publish_cache_route();
        let mut line = if default_changed || cost {
            format!("Tools are set to {}.", tools.name())
        } else {
            self.tools_line()
        };
        if cost {
            line.push(' ');
            line.push_str(self.tools_timing());
            if self.tools_timing() == AFTER_STOP {
                line.push_str(
                    " That turn reads the whole conversation again without the prompt cache.",
                );
            }
        }
        if let Some(current) = agy_keeps {
            line.push_str(&format!(
                " This conversation keeps {}. {NEW_FOR_AGY}",
                current.name()
            ));
        }
        if default_changed && self.crew.is_some() {
            line.push_str(" New workers get the new tools. Existing workers keep theirs.");
        }
        Ok((line, true))
    }

    fn tools_registration_differs(&self) -> bool {
        self.settings.mode == Mode::Agent
            && self
                .workflow()
                .context()
                .agent_configs
                .get(MAIN)
                .is_some_and(|config| agents::tools_of(config) != self.settings.tools)
    }

    fn tools_registration_waits(&self) -> bool {
        self.tools_registration_differs() && !self.workflow().active_subagents().is_empty()
    }

    /// The framework's next handover uses the registered config. Replace it
    /// between turns, when the old workflow has no workers left to drive.
    pub(crate) async fn register_tools_when_idle(&mut self) {
        if !self.tools_registration_differs() || !self.workflow().active_subagents().is_empty() {
            return;
        }
        if self.conversation_started()
            && let Err(error) = self.workflow().checkpoint().await
        {
            self.say(
                Level::Warn,
                &format!("Couldn't update tools for handover ({error})."),
            );
            return;
        }
        if let Err(error) = crate::blocking(|| self.reopen_workflow()) {
            self.say(
                Level::Warn,
                &format!("Couldn't update tools for handover ({error})."),
            );
        }
    }

    pub(crate) fn settle_tools(&mut self) {
        if let Some(result) = self.conversation_result() {
            let run = result.agent_run_id;
            let current = agents::tools_of(&result.info().agent_config);
            if self.settings.tools_pending.get(&run) == Some(&current) {
                self.settings.tools_pending.remove(&run);
                self.save_session();
            }
        }
        self.publish_tools();
    }
}
