//! Its own process, because what the hook remembers is shared by all of one: these panics would
//! push out those of a test that runs at the same time.

use jobs::Jobs;
use tyr::guard::{guard_worker, install_hook, run};

#[test]
fn a_panic_in_a_planner_job_keeps_its_location_and_leaves_none_behind() {
    install_hook();
    let mut jobs = Jobs::new(2, "test-", Some(|_| guard_worker()));
    for _ in 0..20 {
        let line = line!() + 3;
        let result = run(|| {
            jobs.for_each(&mut [0; 16], |robot, _| {
                assert!(robot < 4, "no plan for robot {robot}");
            });
        });
        let panic = result.unwrap_err();
        assert_eq!(panic.message, "no plan for robot 4");
        assert!(panic.location.starts_with(&format!("{}:{line}:", file!())), "{}", panic.location);
    }

    // The other jobs of those ticks panicked too, but this one never passed the hook.
    for robot in 5..16 {
        let payload = format!("no plan for robot {robot}");
        let panic = run(|| std::panic::resume_unwind(Box::new(payload))).unwrap_err();
        assert_eq!(panic.location, "", "that of an earlier tick");
    }
}
