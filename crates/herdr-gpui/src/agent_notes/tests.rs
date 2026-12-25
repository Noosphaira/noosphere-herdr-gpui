#![allow(clippy::unwrap_used)]
use super::*;
use std::sync::Arc;

#[gpui::test]
fn switched_host_cannot_receive_submit_even_with_matching_pane_and_boot(
    cx: &mut gpui::TestAppContext,
) {
    let (view, cx) = cx.add_window_view(crate::sidebar::layout_tests::fixture_window);
    cx.update(|_, cx| {
        view.update(cx, |view, cx| {
            let mut shown = crate::sidebar::layout_tests::snapshot(2);
            let agent = shown.agents.first_mut().unwrap();
            agent.agent_status = AgentStatus::Idle;
            let pane = agent.pane_id.clone();
            let record = serde_json::json!({
                "pane_id": pane, "workspace_id": "w0", "tab_id": "t0", "label": null,
                "cwd": null, "foreground_cwd": null, "focused": true,
                "right_click_passthrough": false
            });
            shown.panes.push(serde_json::from_value(record).unwrap());
            view.live.snapshot = Some(Arc::new(shown));
            let restored = std::rc::Rc::new(std::cell::Cell::new(false));
            let flag = restored.clone();
            view.deliver_notes(
                Some(pane),
                true,
                "notes".into(),
                move |_, _| {
                    flag.set(true);
                    true
                },
                cx,
            );
            let delivery = view.deliveries.0.pop().unwrap();
            assert!(view.can_submit_notes(&delivery));
            let original = view.live.snapshot.clone().unwrap();
            let mut blocked = (*original).clone();
            blocked.agents[0].agent_status = AgentStatus::Blocked;
            view.live.snapshot = Some(Arc::new(blocked));
            assert!(!view.can_submit_notes(&delivery));
            view.live.snapshot = Some(original);
            view.endpoints[view.selected_endpoint].generation += 1;
            assert!(!view.can_submit_notes(&delivery));
            view.endpoints[view.selected_endpoint].generation -= 1;
            view.endpoints[view.selected_endpoint].id = "other-host".into();
            assert!(!view.can_submit_notes(&delivery));
            view.submit_notes(delivery, cx);
            assert!(restored.get());
        })
    });
}
