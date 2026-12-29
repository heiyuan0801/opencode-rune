use super::{Delivery, Prompt, Server, WireError};

impl Server {
    /// Desktop's `applySelection`: a prompt that runs now (a steer, or any prompt to an idle
    /// session) switches the session's agent, then its model, before it's admitted. A queued one
    /// mustn't reconfigure the turn it waits behind, so it only records its choice.
    pub(crate) async fn apply_choice(&self, session: &str, prompt: &Prompt) -> Result<(), WireError> {
        if prompt.delivery == Some(Delivery::Queue) {
            return Ok(());
        }
        // A receipt check may have found a completed switch but no prompt. Preserve
        // the original metadata and skip only the portions that actually took effect.
        let checked = prompt.admission.as_deref();
        let mut changed_agent = false;
        if let Some(agent) = &prompt.agent
            && checked.is_none_or(|a| a.previous_agent.is_empty() || a.previous_agent != *agent)
        {
            self.switch_agent(session, agent).await?;
            changed_agent = true;
        }
        if let Some(m) = &prompt.model {
            let unchanged = checked.and_then(|a| a.previous.as_ref()).is_some_and(|prev| {
                m.provider == prev.provider && m.id == prev.id &&
                    (m.variant == prev.variant || (matches!(m.variant.as_str(), "" | "default")
                        && matches!(prev.variant.as_str(), "" | "default")))
            });
            if changed_agent || !unchanged { self.switch_model(session, m).await?; }
        }
        Ok(())
    }
}
