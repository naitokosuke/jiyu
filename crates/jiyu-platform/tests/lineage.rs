use jiyu_platform::listen::Processes;

#[test]
fn the_lineage_of_a_process_stops_before_init() {
    let lineage = Processes::new().lineage(std::process::id());
    assert!(lineage.pids.len() > 1, "{:?}", lineage.pids);
    assert!(!lineage.pids.contains(&1), "{:?}", lineage.pids);
    assert!(!lineage.command_pids.contains(&1), "{:?}", lineage.command_pids);
}
