use super::*;

#[test]
fn explicit_graphs_are_read_only_until_a_simple_team_is_selected() {
    let mut drafts = Drafts::default();
    for key in ["stages", "limits"] {
        let mut team = state().teams.remove(0);
        team.extra.insert(key.into(), json!({}));
        drafts.load_team(Some(&team));
        assert!(drafts.team_is_read_only());
        assert_eq!(drafts.team("app").unwrap(), team);
        drafts.load_team(state().teams.first());
        assert!(!drafts.team_is_read_only());
    }
}
