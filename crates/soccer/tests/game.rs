//! Whole games in the small world of `sim`: the rules and the promises of the tick.
//!
//! What is asserted is what must hold whatever the tuning: distances the rules ask for, who
//! may kick when, and that the tick is a function of its inputs.

use base::Vec2;
use base::msg::{CommandOwner, Facing, GameState, Kick, ManualOrder, PenaltyPhase, RobotCommand};
use jobs::Jobs;
use soccer::role::Role;
use soccer::{Config, Output, State};

#[global_allocator]
static ALLOC: testkit::CountingAlloc = testkit::CountingAlloc;

mod sim;

use sim::{KEEPER, Sim, THEM, US, id};

fn kicks(out: &Output) -> usize {
    out.commands.robots.iter().filter(|(_, command)| command.kick != Kick::None).count()
}

fn assert_sane(out: &Output, cfg: &Config) {
    for (id, command) in out.commands.robots.iter() {
        assert!(command.velocity.is_finite(), "robot {id}: {command:?}");
        assert!(command.target_angle.rad().is_finite(), "robot {id}: {command:?}");
        assert!(command.velocity.length() <= cfg.profiles.fast.speed * 1.01, "robot {id}: {command:?}");
        assert!(!command.discharge, "robot {id} asks for a discharge");
    }
}

#[test]
fn a_halt_stops_everyone() {
    let mut sim = Sim::new(1, 11, 11);
    sim.game(GameState::Running);
    sim.play(1.0, |_, _, _| {});
    sim.game(GameState::Halt);
    sim.play(1.0, |sim, out, time| {
        assert_eq!(out.commands.robots.len(), 11);
        assert!(out.roles.iter().all(Option::is_none));
        assert_eq!(kicks(out), 0);
        // Robots brake as hard as they can; none speeds up or starts.
        if time > 1.5 * sim.cfg.profiles.fast.speed / sim.cfg.profiles.normal.accel {
            for (id, command) in out.commands.robots.iter() {
                assert_eq!(command.velocity, Vec2::ZERO, "robot {id} still moves {time} s into the halt");
            }
        }
    });
}

#[test]
fn in_a_stop_everyone_keeps_away_from_the_ball_and_drives_slowly() {
    testkit::for_seeds(5, |seed| {
        let mut sim = Sim::new(seed, 11, 11);
        // A ball the robots have to make room around, not in the empty centre.
        sim.put_ball(Vec2::new(-2500.0, 1200.0));
        sim.game(GameState::Stop);
        let radius = sim.world.field.robot_radius;
        sim.play(8.0, |sim, out, time| {
            assert_sane(out, &sim.cfg);
            assert_eq!(kicks(out), 0, "seed {seed}: a kick in a stop");
            for (id, command) in out.commands.robots.iter() {
                // The rules allow 1.5 m/s.
                assert!(command.velocity.length() <= 1500.0, "seed {seed}: robot {id} at {command:?}");
            }
            if time > 5.0 {
                for (id, robot) in sim.ours() {
                    let gap = robot.position.distance(sim.ball()) - radius;
                    assert!(gap >= 500.0, "seed {seed}: robot {id} is {gap} mm from the ball in a stop");
                }
            }
        });
    });
}

#[test]
fn at_their_free_kick_everyone_keeps_away_from_the_ball() {
    testkit::for_seeds(5, |seed| {
        let mut sim = Sim::new(seed, 11, 11);
        sim.put_ball(Vec2::new(-1500.0, -2000.0));
        sim.game(GameState::Stop);
        sim.play(5.0, |_, _, _| {});
        sim.game(GameState::FreeKick { team: THEM });
        let radius = sim.world.field.robot_radius;
        sim.play(4.0, |sim, out, _| {
            assert_eq!(kicks(out), 0, "seed {seed}: a kick at their free kick");
            for (id, robot) in sim.ours() {
                let gap = robot.position.distance(sim.ball()) - radius;
                assert!(gap >= 500.0, "seed {seed}: robot {id} is {gap} mm from the ball");
            }
        });
    });
}

#[test]
fn at_a_kickoff_everyone_stays_in_our_half() {
    for (team, ready) in [(THEM, false), (THEM, true), (US, false)] {
        testkit::for_seeds(3, |seed| {
            let mut sim = Sim::new(seed, 11, 11);
            sim.game(GameState::Stop);
            sim.play(4.0, |_, _, _| {});
            sim.game(GameState::Kickoff { team, ready });
            let radius = sim.world.field.robot_radius;
            sim.play(6.0, |sim, out, time| {
                if team == THEM || !ready {
                    assert_eq!(kicks(out), 0, "seed {seed}: a kick before the kickoff is ours to take");
                }
                for (id, robot) in sim.ours() {
                    let kicker = matches!(out.roles[id.index()], Some(Role::CircleBall { .. }));
                    // The rules let the kicker alone stand anywhere near the ball.
                    if kicker {
                        continue;
                    }
                    // Whoever was in the other half has had the time to come back.
                    if time > 4.0 {
                        assert!(
                            robot.position.x <= -radius + 20.0,
                            "seed {seed}: robot {id} at {} in a kickoff of {team:?}",
                            robot.position
                        );
                        let gap = robot.position.distance(sim.ball()) - radius;
                        assert!(gap >= 500.0, "seed {seed}: robot {id} is {gap} mm from the ball");
                    }
                }
            });
        });
    }
}

#[test]
fn at_a_penalty_everyone_but_keeper_and_kicker_waits_behind_the_ball() {
    for team in [US, THEM] {
        testkit::for_seeds(3, |seed| {
            let mut sim = Sim::new(seed, 11, 11);
            let goal_x =
                if team == US { sim.world.field.half_length() } else { -sim.world.field.half_length() };
            // The mark is 8 m from the goal in division A.
            let mark = Vec2::new(goal_x - goal_x.signum() * 8000.0, 0.0);
            sim.put_ball(mark);
            sim.game(GameState::Stop);
            sim.play(4.0, |_, _, _| {});
            sim.game(GameState::Penalty { team, phase: PenaltyPhase::Prepare });
            let radius = sim.world.field.robot_radius;
            sim.play(8.0, |sim, out, time| {
                assert_eq!(kicks(out), 0, "seed {seed}: a kick while the penalty is prepared");
                if time < 6.0 {
                    return;
                }
                for (id, robot) in sim.ours() {
                    let role = out.roles[id.index()];
                    if matches!(role, Some(Role::Goalie | Role::PenaltyKicker)) {
                        continue;
                    }
                    // Behind the ball as seen from the goal that is shot at, by 1 m.
                    let behind = (mark.x - robot.position.x) * goal_x.signum() - radius;
                    assert!(
                        behind >= 1000.0,
                        "seed {seed}: robot {id} ({role:?}) at {} is {behind} mm behind the ball",
                        robot.position
                    );
                }
                if team == THEM {
                    let keeper = sim.world.team(US).get(id(KEEPER)).expect("the keeper is on the field");
                    assert!(
                        (keeper.position.x - goal_x).abs() <= radius,
                        "seed {seed}: the keeper at {} is off its line",
                        keeper.position
                    );
                }
            });
        });
    }
}

#[test]
fn nobody_kicks_while_the_ball_may_not_be_touched() {
    let target = Vec2::new(1000.0, 1000.0);
    let states = [
        GameState::Stop,
        GameState::FreeKick { team: THEM },
        GameState::Kickoff { team: THEM, ready: true },
        GameState::Kickoff { team: US, ready: false },
        GameState::Penalty { team: THEM, phase: PenaltyPhase::Ready },
        GameState::Penalty { team: US, phase: PenaltyPhase::Prepare },
        GameState::BallPlacement { team: THEM, target },
        GameState::Timeout { team: US },
        GameState::Unknown,
        GameState::Lost,
    ];
    for game in states {
        let mut sim = Sim::new(3, 8, 8);
        // Right in front of a robot that faces it, where a kick would count.
        let robot = *sim.world.team(US).get(id(3)).expect("robot 3 is on the field");
        sim.put_ball(robot.position + Vec2::new(sim.world.field.robot_radius + 22.0, 0.0));
        sim.feedback.robots.insert(
            id(3),
            base::msg::RobotFeedback { time: sim.world.time, ball_contact: true, ..Default::default() },
        );
        sim.game(game);
        sim.play(3.0, |_, out, time| {
            assert_eq!(kicks(out), 0, "a kick {time} s into {game:?}");
        });
    }
}

#[test]
fn the_keeper_stays_in_its_area_and_the_others_out_of_it() {
    testkit::for_seeds(3, |seed| {
        let mut sim = Sim::new(seed, 11, 11);
        sim.game(GameState::Stop);
        sim.play(4.0, |_, _, _| {});
        sim.game(GameState::Running);
        let area = sim.world.field.own_penalty_area(0.0, 400.0);
        sim.play(12.0, |sim, out, time| {
            assert_sane(out, &sim.cfg);
            for (id, robot) in sim.ours() {
                let inside = area.contains(robot.position);
                if id.index() == KEEPER {
                    // It may step out a little to clear a ball just outside.
                    assert!(
                        area.expanded(300.0).contains(robot.position),
                        "seed {seed}: the keeper is at {} after {time} s",
                        robot.position
                    );
                } else {
                    assert!(
                        !inside,
                        "seed {seed}: robot {id} is in our area at {} after {time} s",
                        robot.position
                    );
                }
            }
        });
    });
}

#[test]
fn manual_and_benched_robots_take_no_role() {
    let mut sim = Sim::new(4, 8, 8);
    sim.game(GameState::Running);
    let target = Vec2::new(-1000.0, 3000.0);
    sim.manual
        .orders
        .insert(id(2), ManualOrder::GoTo { target, facing: Facing::Point { point: Vec2::ZERO } });
    sim.manual.orders.insert(id(5), ManualOrder::Bench { command: RobotCommand::HALT });
    assert_eq!(sim.manual.owner(id(2)), CommandOwner::Manual);
    assert_eq!(sim.manual.owner(id(5)), CommandOwner::Bench);

    sim.play(4.0, |_, out, _| {
        assert_eq!(out.roles[2], None);
        assert_eq!(out.roles[5], None);
        // The driver sends the bench command; the AI has none for that robot.
        assert_eq!(out.commands.robots.get(id(5)), None);
        assert_eq!(out.commands.robots.len(), 7);
        // Six robots are left for the required roles.
        assert!(out.roles.iter().flatten().any(|role| *role == Role::Goalie));
    });
    let robot = sim.world.team(US).get(id(2)).expect("robot 2 is on the field");
    assert!(robot.position.distance(target) < 50.0, "the manual robot is at {}", robot.position);
}

#[test]
fn a_world_that_was_not_turned_halts_everyone() {
    let mut sim = Sim::new(5, 6, 6);
    sim.game(GameState::Running);
    sim.world.referee.positive_half = US;
    sim.play(0.5, |_, out, _| {
        assert_eq!(out.commands.robots.len(), 6);
        assert!(out.commands.robots.iter().all(|(_, command)| *command == RobotCommand::HALT));
    });
}

#[test]
fn every_robot_on_the_field_gets_one_role_and_no_role_is_given_twice() {
    let target = Vec2::new(-2000.0, 1500.0);
    let states = [
        GameState::Stop,
        GameState::Running,
        GameState::FreeKick { team: US },
        GameState::FreeKick { team: THEM },
        GameState::Kickoff { team: US, ready: true },
        GameState::Kickoff { team: THEM, ready: false },
        GameState::Penalty { team: US, phase: PenaltyPhase::Ready },
        GameState::Penalty { team: THEM, phase: PenaltyPhase::InPlay },
        GameState::BallPlacement { team: US, target },
        GameState::BallPlacement { team: THEM, target },
    ];
    for game in states {
        for robots in [1, 3, 6, 8, 11, 16] {
            let mut sim = Sim::new(robots as u64, robots, 11);
            sim.game(game);
            sim.play(1.0, |_, out, _| {
                let mut keys = Vec::new();
                for role in out.roles.iter().take(robots) {
                    let role =
                        role.unwrap_or_else(|| panic!("a robot without a role in {game:?} with {robots}"));
                    assert!(!keys.contains(&role.key()), "{:?} twice in {game:?}", role.key());
                    keys.push(role.key());
                }
                assert_eq!(out.roles[KEEPER], Some(Role::Goalie), "{game:?} with {robots}");
            });
        }
    }
}

#[test]
fn the_same_inputs_give_the_same_outputs() {
    let mut inline = Jobs::inline();
    let mut pool = Jobs::new(4, "soccer-test-", None);
    let mut alone = Sim::new(9, 11, 11);
    let mut together = Sim::new(9, 11, 11);
    for game in [GameState::Stop, GameState::Running, GameState::FreeKick { team: US }] {
        alone.game(game);
        together.game(game);
        for _ in 0..300 {
            let one = alone.step(&mut inline);
            let four = together.step(&mut pool);
            assert_eq!(one, four);
        }
    }
    assert_eq!(alone.state, together.state);
    assert_eq!(alone.world, together.world);
}

#[test]
fn a_tick_does_not_allocate() {
    let target = Vec2::new(-2000.0, 1500.0);
    let states = [
        GameState::Halt,
        GameState::Stop,
        GameState::Running,
        GameState::FreeKick { team: US },
        GameState::FreeKick { team: THEM },
        GameState::Kickoff { team: US, ready: true },
        GameState::Kickoff { team: THEM, ready: false },
        GameState::Penalty { team: US, phase: PenaltyPhase::Ready },
        GameState::Penalty { team: THEM, phase: PenaltyPhase::Prepare },
        GameState::BallPlacement { team: US, target },
        GameState::BallPlacement { team: THEM, target },
    ];
    let mut jobs = Jobs::inline();
    let mut sim = Sim::new(11, 11, 11);
    sim.manual.orders.insert(id(7), ManualOrder::Intercept);
    let mut out = Output::default();
    for game in states {
        sim.game(game);
        for _ in 0..150 {
            sim.step(&mut jobs);
            testkit::assert_no_alloc(|| sim.run(&mut jobs, &mut out));
        }
    }
}

#[test]
fn the_state_survives_being_written_and_read() {
    use base::schema::Record;
    // What a reload or a recording does with the state, after a game has filled it.
    let mut sim = Sim::new(12, 11, 11);
    for game in [GameState::Stop, GameState::Running] {
        sim.game(game);
        sim.play(3.0, |_, _, _| {});
    }
    let mut bytes = vec![0; <State as Record>::SIZE];
    sim.state.write(&mut bytes);
    assert_eq!(State::read(&bytes), Some(sim.state));
}

#[test]
fn an_open_goal_is_scored_on() {
    testkit::for_seeds(5, |seed| {
        let mut sim = Sim::new(seed, 6, 0);
        sim.put_ball(Vec2::new(1500.0, 800.0 - 400.0 * seed as f32));
        sim.game(GameState::Running);
        let field = sim.world.field;
        let mut scored = None;
        sim.play(15.0, |sim, _, time| {
            let ball = sim.ball();
            if scored.is_none() && ball.x > field.half_length() && ball.y.abs() < field.goal_width / 2.0 {
                scored = Some(time);
            }
        });
        assert!(scored.is_some(), "seed {seed}: no goal in 15 s, the ball is at {}", sim.ball());
    });
}
