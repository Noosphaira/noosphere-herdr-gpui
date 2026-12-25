//! Delivering notes the user wrote to the agent they are about, whether they
//! annotate a page the agent showed or review the changes it made. A batch
//! goes one way only: to the agent when it waits in `browser feedback
//! --wait`, otherwise pasted into its pane once it is idle, and kept for
//! `browser feedback` when its pane is gone or must not be typed into.
use crate::{
    HerdrWindow, browser::Feedback, connection::ConnectionBridge, terminal::InputTarget,
    window::Flash,
};
use gpui::{ClipboardItem, Context};
use herdr_client::protocol::{
    AgentStatus, ClientKeyCode, ClientKeyKind, ClientPaneInputEvent, ClientShellAgent,
    ClientShellSnapshot,
};
use std::time::{Duration, Instant};

/// How long a batch waits for a busy agent before it is pasted anyway, or,
/// when the agent is asking a question, kept for `browser feedback`.
const HOLD: Duration = Duration::from_secs(120);
/// Lets the agent's input take the paste before Enter submits it.
const SUBMIT_DELAY: Duration = Duration::from_millis(150);

/// Page annotations and code reviews each restore their own draft format.
type RestoreDraft = Box<dyn FnOnce(&mut HerdrWindow, &mut Context<HerdrWindow>) -> bool>;

/// Notes on the way to an agent's pane, waiting for it to be idle.
struct Delivery {
    endpoint: String,
    generation: u64,
    pane_id: String,
    agent: Option<String>,
    restore: RestoreDraft,
    boot_id: String,
    text: String,
    until: Instant,
}

/// The window's notes still waiting for their agents.
#[derive(Default)]
pub(crate) struct Deliveries(Vec<Delivery>);

impl Deliveries {
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }
}

/// The agent in `pane_id`, if Herdr sees one there.
pub(crate) fn agent<'a>(
    snapshot: &'a ClientShellSnapshot,
    pane_id: &str,
) -> Option<&'a ClientShellAgent> {
    snapshot
        .agents
        .iter()
        .find(|agent| agent.pane_id == pane_id)
}

fn enter() -> ClientPaneInputEvent {
    ClientPaneInputEvent::Key {
        code: ClientKeyCode::Enter,
        modifiers: 0,
        kind: ClientKeyKind::Press,
        repeat_count: 1,
        shifted_codepoint: None,
        generated_text: None,
        tracks_release: false,
        physical_key_id: None,
        windows_record: None,
    }
}

impl HerdrWindow {
    /// Sends `text` to the agent in `pane_id`. `here` says whether this
    /// window shows the daemon that pane belongs to; only then can it be
    /// typed into. `None` copies the notes, since no agent asked for them.
    pub(crate) fn deliver_notes(
        &mut self,
        pane_id: Option<String>,
        here: bool,
        text: String,
        restore: impl FnOnce(&mut Self, &mut Context<Self>) -> bool + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(pane_id) = pane_id else {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            self.show_flash(
                Flash::success("No agent to send to, so the notes were copied"),
                cx,
            );
            return;
        };
        if !here {
            let warning = if restore(self, cx) {
                "Host changed. Notes restored to the original tab."
            } else {
                cx.default_global::<Feedback>()
                    .keep(crate::browser::Batch { pane_id, text });
                "Host changed. Notes kept for `browser feedback`."
            };
            self.show_flash(Flash::warning(warning), cx);
            return;
        }
        let waiting = cx
            .try_global::<Feedback>()
            .is_some_and(|feedback| feedback.is_waiting(&pane_id));
        let snapshot = self.live.snapshot.clone();
        let shown = snapshot.as_deref().filter(|snapshot| {
            snapshot
                .panes
                .iter()
                .any(|candidate| candidate.pane_id == pane_id)
        });
        let flash = if waiting {
            cx.default_global::<Feedback>()
                .keep(crate::browser::Batch { pane_id, text });
            Flash::success("Notes sent to the waiting agent")
        } else if let Some((snapshot, found)) =
            shown.and_then(|snapshot| Some((snapshot, agent(snapshot, &pane_id)?)))
        {
            let busy = matches!(
                found.agent_status,
                AgentStatus::Working | AgentStatus::Blocked
            );
            let endpoint = &self.endpoints[self.selected_endpoint];
            self.deliveries.0.push(Delivery {
                endpoint: endpoint.id.clone(),
                generation: endpoint.generation,
                agent: found.agent.clone(),
                restore: Box::new(restore),
                pane_id,
                boot_id: snapshot.boot_id.clone(),
                text,
                until: Instant::now() + HOLD,
            });
            if busy {
                Flash::success("Notes will go to the agent once it is idle")
            } else {
                Flash::success("Notes queued for the agent")
            }
        } else if shown.is_some() {
            // A shell, not an agent: Enter there would run the notes.
            cx.default_global::<Feedback>()
                .keep(crate::browser::Batch { pane_id, text });
            Flash::warning("No agent runs in that pane; notes kept for `browser feedback`")
        } else {
            cx.default_global::<Feedback>()
                .keep(crate::browser::Batch { pane_id, text });
            Flash::warning("The agent's pane is not here; notes kept for `browser feedback`")
        };
        self.show_flash(flash, cx);
    }

    /// Pastes held notes into agents that became idle. Runs every tick.
    pub(crate) fn poll_deliveries(&mut self, cx: &mut Context<Self>) {
        if self.deliveries.0.is_empty() {
            return;
        }
        let now = Instant::now();
        let deliveries = std::mem::take(&mut self.deliveries.0);
        for delivery in deliveries {
            if !self.same_recipient(&delivery) {
                self.restore_notes(delivery, cx);
                continue;
            }
            let waiting = cx
                .try_global::<Feedback>()
                .is_some_and(|feedback| feedback.is_waiting(&delivery.pane_id));
            let snapshot = self.live.snapshot.clone();
            let present = snapshot.as_deref().filter(|snapshot| {
                snapshot.boot_id == delivery.boot_id
                    && snapshot
                        .panes
                        .iter()
                        .any(|pane| pane.pane_id == delivery.pane_id)
            });
            let status = present
                .and_then(|snapshot| agent(snapshot, &delivery.pane_id))
                .map(|agent| agent.agent_status);
            let busy = matches!(status, Some(AgentStatus::Working | AgentStatus::Blocked));
            if present.is_some() && !waiting && busy && now < delivery.until {
                self.deliveries.0.push(delivery);
                continue;
            }
            // Only a running agent's prompt is typed into. A pane whose agent
            // exited is a shell, where Enter would run the pasted text, quotes
            // included; an agent asking the user something must not have its
            // answer typed by a paste. Both fetch the notes instead.
            let typable = matches!(
                status,
                Some(AgentStatus::Idle | AgentStatus::Done | AgentStatus::Working)
            );
            if waiting || present.is_none() || !typable {
                cx.default_global::<Feedback>().keep(crate::browser::Batch {
                    pane_id: delivery.pane_id,
                    text: delivery.text,
                });
                if !waiting {
                    self.show_flash(
                        Flash::warning("The agent is not ready; notes kept for `browser feedback`"),
                        cx,
                    );
                }
                continue;
            }
            self.paste_into_pane(delivery, cx);
        }
    }

    fn paste_into_pane(&mut self, delivery: Delivery, cx: &mut Context<Self>) {
        let target = InputTarget::Pane(delivery.pane_id.clone());
        let pasted = self.endpoints[self.selected_endpoint]
            .connection
            .handle
            .as_ref()
            .ok_or(crate::Error::NotConnected)
            .and_then(|handle| {
                ConnectionBridge::send_input(
                    handle,
                    &delivery.boot_id,
                    &target,
                    ClientPaneInputEvent::Paste(delivery.text.clone()),
                )
                .map_err(crate::Error::from)
            });
        if let Err(error) = pasted {
            tracing::warn!(%error, "Could not paste notes into the agent's pane");
            cx.default_global::<Feedback>().keep(crate::browser::Batch {
                pane_id: delivery.pane_id,
                text: delivery.text,
            });
            self.show_flash(
                Flash::warning("Could not reach the agent; notes kept for `browser feedback`"),
                cx,
            );
            return;
        }
        let timer = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            timer.timer(SUBMIT_DELAY).await;
            this.update(cx, |this, cx| this.submit_notes(delivery, cx))
                .ok();
        })
        .detach();
    }

    fn same_recipient(&self, delivery: &Delivery) -> bool {
        let endpoint = &self.endpoints[self.selected_endpoint];
        endpoint.id == delivery.endpoint
            && endpoint.generation == delivery.generation
            && self.live.snapshot.as_ref().is_some_and(|snapshot| {
                snapshot.boot_id == delivery.boot_id
                    && agent(snapshot, &delivery.pane_id)
                        .is_none_or(|found| found.agent == delivery.agent)
            })
    }

    fn can_submit_notes(&self, delivery: &Delivery) -> bool {
        self.same_recipient(delivery)
            && self.live.snapshot.as_ref().is_some_and(|snapshot| {
                snapshot
                    .panes
                    .iter()
                    .any(|pane| pane.pane_id == delivery.pane_id)
                    && agent(snapshot, &delivery.pane_id).is_some_and(|found| {
                        matches!(
                            found.agent_status,
                            AgentStatus::Idle | AgentStatus::Done | AgentStatus::Working
                        )
                    })
            })
    }

    fn submit_notes(&mut self, delivery: Delivery, cx: &mut Context<Self>) {
        // The user may have switched hosts or the pane returned to a shell since the paste.
        if self.can_submit_notes(&delivery)
            && let Some(handle) = self.endpoints[self.selected_endpoint]
                .connection
                .handle
                .as_ref()
        {
            let target = InputTarget::Pane(delivery.pane_id.clone());
            match ConnectionBridge::send_input(handle, &delivery.boot_id, &target, enter()) {
                Ok(()) => return,
                Err(error) => tracing::warn!(%error, "Could not submit notes in the agent's pane"),
            }
        }
        self.restore_notes(delivery, cx);
    }

    fn restore_notes(&mut self, delivery: Delivery, cx: &mut Context<Self>) {
        let warning = if (delivery.restore)(self, cx) {
            "Notes restored. Check the original pane before resending."
        } else {
            cx.default_global::<Feedback>().keep(crate::browser::Batch {
                pane_id: delivery.pane_id,
                text: delivery.text,
            });
            "Submission interrupted. Notes kept for `browser feedback`."
        };
        self.show_flash(Flash::warning(warning), cx);
    }
}

#[cfg(test)]
mod tests;
