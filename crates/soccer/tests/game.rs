//! Whole games in the small world of `sim`: the rules and the promises of the tick.
//!
//! What is asserted is what must hold whatever the tuning: distances the rules ask for, who
//! may kick when, and that the tick is a function of its inputs.

use base::geom::Segment;
use base::msg::raw::Command;
use base::msg::{CommandOwner, Facing, GameState, Kick, ManualOrder, PenaltyPhase, RobotCommand};
use base::{Angle, Duration, Vec2};
use jobs::Jobs;
use playbook::{After, Area, Ball, Lift, Play, Runner};
use soccer::role::Role;
use soccer::script::Phase;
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
    let mut speeds = [f32::MAX; 16];
    let mut moving = 0;
    sim.play(2.5, |_, out, time| {
        assert_eq!(out.commands.robots.len(), 11);
        assert!(out.roles.iter().all(Option::is_none));
        assert_eq!(kicks(out), 0);
        moving = 0;
        for (id, command) in out.commands.robots.iter() {
            // Robots brake; none speeds up or starts.
            let speed = command.velocity.length();
            assert!(speed <= speeds[id.index()] + 1e-3, "robot {id} speeds up {time} s into the halt");
            speeds[id.index()] = speed;
            moving += usize::from(speed > 0.0);
        }
    });
    assert_eq!(moving, 0, "robots still move 2.5 s into the halt");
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
                    // Whoever was in the other half has had the time to come back.
                    if time <= 4.0 {
                        continue;
                    }
                    // The game controller waits for the kicker too, and it sees robots a little
                    // off from where they are.
                    assert!(
                        robot.position.x <= -radius - 30.0,
                        "seed {seed}: robot {id} at {} in a kickoff of {team:?}",
                        robot.position
                    );
                    // The rules let the kicker alone into the centre circle. It does not touch
                    // the ball yet.
                    let kicker = matches!(out.roles[id.index()], Some(Role::CircleBall { .. }));
                    let gap = robot.position.distance(sim.ball()) - radius;
                    let room = if kicker { 100.0 } else { 500.0 };
                    assert!(gap >= room, "seed {seed}: robot {id} is {gap} mm from the ball");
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
fn a_team_that_is_switched_off_only_carries_out_manual_orders() {
    let mut sim = Sim::new(6, 6, 6);
    sim.game(GameState::Running);
    sim.on = false;
    let target = Vec2::new(-1000.0, 3000.0);
    sim.manual
        .orders
        .insert(id(2), ManualOrder::GoTo { target, facing: Facing::Point { point: Vec2::ZERO } });
    sim.play(4.0, |_, out, _| {
        assert_eq!(out.roles, [None; 16]);
        for (robot, command) in out.commands.robots.iter() {
            assert!(robot == id(2) || *command == RobotCommand::HALT, "robot {robot}: {command:?}");
        }
        assert_eq!(out.commands.robots.len(), 6);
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
fn commands_are_planned_for_when_they_take_effect() {
    let mut sim = Sim::new(5, 6, 6);
    sim.cfg.prediction = Duration::from_millis(125);
    sim.game(GameState::Running);
    // The world's time is the tick's here, so the loop is the prediction and the wait.
    let waited = Duration::from_millis(7);
    sim.arrival = Some(sim.world.time - waited);
    sim.run(&mut Jobs::inline(), &mut Output::default());
    let planned_for = sim.state.sent[1].newest().map(|sent| sent.from);
    assert_eq!(planned_for, Some(sim.world.time + sim.cfg.prediction + waited));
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
    for sim in [&mut alone, &mut together] {
        assert!(sim.cfg.plays.list.push(crossing()));
        sim.put_ball(BALL);
    }
    for game in [GameState::Stop, GameState::Running] {
        alone.game(game);
        together.game(game);
        for _ in 0..300 {
            let one = alone.step(&mut inline);
            let four = together.step(&mut pool);
            assert_eq!(one, four);
        }
    }
    // Then a play from its line-up to its end.
    let phases = |sim: &mut Sim, jobs: &mut Jobs| {
        let mut all = vec![];
        free_kick_with(sim, jobs, BALL, 10.0, |sim, out| all.push((sim.state.script.phase(), *out)));
        all
    };
    let (one, four) = (phases(&mut alone, &mut inline), phases(&mut together, &mut pool));
    assert!(one.iter().any(|(phase, _)| *phase == Phase::PlayOn));
    assert!(one == four);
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
    assert!(sim.cfg.plays.list.push(crossing()));
    let mut out = Output::default();
    for game in states {
        sim.game(game);
        for _ in 0..150 {
            sim.step(&mut jobs);
            testkit::assert_no_alloc(|| sim.run(&mut jobs, &mut out));
        }
    }
    // A play from its line-up to its end, without the robot that is held by hand.
    let mut sim = Sim::new(11, 11, 0);
    assert!(sim.cfg.plays.list.push(crossing()));
    let mut seen = vec![];
    free_kick(&mut sim, BALL, 10.0, |sim, _| {
        testkit::assert_no_alloc(|| sim.run(&mut jobs, &mut out));
        seen.push(sim.state.script.phase());
    });
    for phase in [Phase::LineUp, Phase::Kick, Phase::PlayOn] {
        assert!(seen.contains(&phase), "{phase:?}");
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

/// Not a rule, and the one test here about what the robots achieve: it shows that roles,
/// tactics, skills, navigation and the kick work together at all. No value in it is tuned;
/// 15 s is several times what any sensible play needs.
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

/// How often any robot changed its role (by key) between `from` seconds and the end.
fn role_changes(sim: &mut Sim, seconds: f32, from: f32) -> usize {
    let mut previous = [None; 16];
    let mut changes = 0;
    sim.play(seconds, |_, out, time| {
        let keys = out.roles.map(|role| role.map(|role| role.key()));
        if time > from {
            changes += keys.iter().zip(&previous).filter(|(now, before)| now != before).count();
        }
        previous = keys;
    });
    changes
}

#[test]
fn with_a_ball_at_rest_the_roles_settle() {
    // TyrSharp counted a supporter towards the crowd of its own zone (`Zone.cs:50-56`), so
    // one that joined two defenders in a zone was sent away, and back, about twice a second.
    for game in [GameState::Stop, GameState::Kickoff { team: US, ready: false }] {
        testkit::for_seeds(5, |seed| {
            let mut sim = Sim::new(seed, 11, 11);
            if game == GameState::Stop {
                sim.put_ball(Vec2::new(-1200.0, 800.0));
            }
            sim.game(game);
            let changes = role_changes(&mut sim, 25.0, 12.0);
            assert_eq!(changes, 0, "seed {seed}: roles still change in {game:?}");
        });
    }
}

#[test]
fn without_the_keeper_every_other_robot_still_has_a_role() {
    for keeper_is in ["absent", "manual"] {
        testkit::for_seeds(5, |seed| {
            let mut sim = Sim::new(seed, 6, 6);
            match keeper_is {
                // The referee names a robot that is not on the field: sent off, or a wrong id.
                "absent" => sim.world.referee.goalkeepers[US.index()] = Some(id(12)),
                _ => {
                    sim.manual.orders.insert(id(KEEPER), ManualOrder::Hold);
                }
            }
            sim.game(GameState::Stop);
            sim.play(6.0, |_, _, _| {});
            sim.game(GameState::Kickoff { team: THEM, ready: false });
            let radius = sim.world.field.robot_radius;
            let driven = if keeper_is == "absent" { 0..6 } else { 1..6 };
            sim.play(8.0, |sim, out, time| {
                for robot in driven.clone() {
                    assert!(out.roles[robot].is_some(), "seed {seed}: robot {robot} has no role");
                }
                assert!(!out.roles.iter().flatten().any(|role| *role == Role::Goalie));
                if time > 4.0 {
                    for robot in driven.clone() {
                        let position = sim.world.team(US).get(id(robot)).expect("on the field").position;
                        assert!(position.x <= -radius, "seed {seed}: robot {robot} at {position}");
                    }
                }
            });
        });
    }
}

#[test]
fn a_robot_the_play_has_no_use_for_still_obeys_the_rules() {
    testkit::for_seeds(5, |seed| {
        let mut sim = Sim::new(seed, 11, 11);
        // One zone, in a penalty area or on the ball: no supporter gets a place, so most of
        // the team is left without a role.
        sim.cfg.know.zones.columns = 1;
        sim.cfg.know.zones.rows = 1;
        sim.game(GameState::Running);
        sim.play(4.0, |_, _, _| {});
        sim.game(GameState::Stop);
        sim.play(5.0, |_, _, _| {});
        sim.game(GameState::Kickoff { team: THEM, ready: false });
        let radius = sim.world.field.robot_radius;
        let mut idle = 0;
        sim.play(8.0, |sim, out, time| {
            idle = out.roles.iter().take(11).filter(|role| role.is_none()).count();
            if time > 5.0 {
                for (id, robot) in sim.ours() {
                    assert!(robot.position.x <= -radius, "seed {seed}: robot {id} at {}", robot.position);
                    let gap = robot.position.distance(sim.ball()) - radius;
                    assert!(gap >= 500.0, "seed {seed}: robot {id} is {gap} mm from the ball");
                }
            }
        });
        assert!(idle > 0, "seed {seed}: the scene was meant to leave robots without a role");
    });
}

#[test]
fn a_robot_that_cannot_kick_does_not_take_the_restart() {
    let restarts = [
        GameState::Kickoff { team: US, ready: true },
        GameState::FreeKick { team: US },
        GameState::Penalty { team: US, phase: PenaltyPhase::Ready },
    ];
    for game in restarts {
        testkit::for_seeds(5, |seed| {
            let mut sim = Sim::new(seed, 8, 8);
            let ball = Vec2::new(-1000.0, 500.0);
            sim.put_ball(ball);
            // The robot nearest the ball has no kicker.
            let nearest = sim
                .ours()
                .filter(|(id, _)| id.index() != KEEPER)
                .min_by(|a, b| a.1.position.distance(ball).total_cmp(&b.1.position.distance(ball)))
                .map(|(id, _)| id)
                .expect("the team has field robots");
            sim.cfg.robots[nearest.index()].flat_kick = false;
            sim.cfg.robots[nearest.index()].chip_kick = false;
            sim.game(game);
            sim.play(3.0, |_, out, _| {
                let role = out.roles[nearest.index()];
                assert!(
                    !matches!(role, Some(Role::CircleBall { .. } | Role::PenaltyKicker)),
                    "seed {seed}: robot {nearest} without a kicker is {role:?} in {game:?}"
                );
            });
        });
    }
}

#[test]
fn the_kicker_of_a_restart_leaves_the_ball_to_the_others() {
    // The rules forbid a second touch before another robot has touched the ball. With few
    // robots the kicker is also the nearest to its own short chip.
    let mut restarts = 0;
    testkit::for_seeds(20, |seed| {
        let mut sim = Sim::new(seed, 4, 0);
        sim.put_ball(Vec2::new(1000.0, 2000.0));
        sim.game(GameState::Stop);
        sim.play(3.0, |_, _, _| {});
        sim.game(GameState::FreeKick { team: US });
        let mut kicker = None;
        let start = sim.ball();
        let reach = sim.world.field.robot_radius + 40.0;
        let mut jobs = Jobs::inline();
        for _ in 0..1200 {
            let out = sim.step(&mut jobs);
            let taker = out.roles.iter().position(|role| matches!(role, Some(Role::CircleBall { .. })));
            if matches!(sim.world.referee.game, GameState::FreeKick { .. }) {
                kicker = taker.or(kicker);
                // The referee: the ball is in play once it has moved.
                if sim.ball().distance(start) > 50.0 {
                    sim.game(GameState::Running);
                    restarts += 1;
                }
                continue;
            }
            let kicker = kicker.expect("somebody took the free kick");
            // Another robot at the ball frees the kicker; until then it keeps off.
            let touched = |robot: usize| {
                let position = sim.world.team(US).get(id(robot)).expect("on the field").position;
                position.distance(sim.ball()) < reach
            };
            if (0..4).any(|robot| robot != kicker && touched(robot)) {
                break;
            }
            assert!(!touched(kicker), "seed {seed}: robot {kicker} touches its own free kick again");
        }
    });
    assert!(restarts > 0, "no free kick was taken, so nothing was tested");
}

#[test]
fn a_robot_on_its_way_to_a_restart_was_not_its_kicker() {
    // Play begins before anyone is at the ball (the referee's countdown ran out, say). The
    // robot that was going to kick has touched nothing, so nothing holds it back.
    let mut sim = Sim::new(3, 6, 0);
    sim.put_ball(Vec2::new(1000.0, 2000.0));
    sim.game(GameState::Stop);
    sim.play(3.0, |_, _, _| {});
    sim.game(GameState::FreeKick { team: US });
    sim.play(0.3, |_, out, _| {
        assert!(out.roles.iter().flatten().any(|role| matches!(role, Role::CircleBall { .. })))
    });
    sim.game(GameState::Running);
    sim.play(0.1, |_, _, _| {});
    assert_eq!(sim.state.restart_kicker, None);
}

#[test]
fn another_robot_at_the_ball_frees_the_kicker_of_a_restart() {
    let mut sim = Sim::new(4, 6, 0);
    sim.game(GameState::Running);
    let robots: Vec<_> = sim.ours().map(|(id, robot)| (id, robot.position)).collect();
    let (kicker, _) = robots[1];
    let (_, other) = robots[2];
    let mut jobs = Jobs::inline();

    // The ball where nobody is: the kicker stays the kicker.
    sim.put_ball(Vec2::new(3000.0, 2500.0));
    assert!(robots.iter().all(|(_, position)| position.distance(sim.ball()) > 500.0));
    sim.state.restart_kicker = Some(kicker);
    sim.step(&mut jobs);
    assert_eq!(sim.state.restart_kicker, Some(kicker));

    // The ball passes another robot, first beside it and then over it.
    for (beside, height) in [(135.0, 0.0), (100.0, 300.0)] {
        sim.put_ball(other + Vec2::new(beside, 0.0));
        sim.world.ball.as_mut().expect("a ball").position.z = height;
        sim.step(&mut jobs);
        assert_eq!(sim.state.restart_kicker, Some(kicker), "{beside} mm beside, {height} mm up");
    }

    // The ball at another robot's front.
    sim.put_ball(other + Vec2::new(110.0, 0.0));
    sim.step(&mut jobs);
    assert_eq!(sim.state.restart_kicker, None);
}

#[test]
fn the_others_leave_room_at_the_ball() {
    let target = Vec2::new(1500.0, -500.0);
    testkit::for_seeds(10, |seed| {
        for game in [
            GameState::Kickoff { team: US, ready: false },
            GameState::FreeKick { team: US },
            GameState::BallPlacement { team: US, target },
        ] {
            let mut sim = Sim::new(seed, 8, 0);
            sim.game(GameState::Stop);
            sim.play(3.0, |_, _, _| {});
            sim.game(game);
            // The ball stays where it is: this simulator has no contact.
            sim.play(4.0, |sim, out, time| {
                // The way to the target of a placement is closed only now, with robots on it.
                let placed = matches!(game, GameState::BallPlacement { .. }) && time > 2.0;
                let closed = Segment::new(sim.ball(), if placed { target } else { sim.ball() });
                for (id, robot) in sim.ours() {
                    let role = out.roles[id.index()];
                    let plays = matches!(role, Some(Role::CircleBall { .. } | Role::BallPlacer { .. }));
                    let gap = closed.distance(robot.position) - sim.world.field.robot_radius;
                    assert!(plays || gap > 200.0, "seed {seed}: {id} is {gap} mm away in {game:?}");
                }
            });
        }
    });
}

#[test]
fn nobody_dribbles_further_than_the_rules_allow() {
    let mut sim = Sim::new(8, 6, 0);
    sim.game(GameState::Running);
    let dribbler = sim.ours().map(|(id, _)| id).nth(3).expect("on the field");
    let mut from = None;
    let mut jobs = Jobs::inline();
    for _ in 0..400 {
        // The ball sticks to the robot, which is the worst that can happen, until the robot backs
        // off: then it rolls on.
        let robot = *sim.world.team(US).get(dribbler).expect("on the field");
        sim.put_ball(robot.position + robot.angle.to_vec() * 100.0);
        sim.world.ball.as_mut().expect("a ball").velocity = robot.velocity.extend(0.0);
        let carried = sim.ball() - *from.get_or_insert(sim.ball());
        if carried.length() > 500.0 && robot.velocity.dot(carried) < 0.0 {
            return;
        }
        assert!(carried.length() < 1000.0, "the robot took the ball {} mm far", carried.length());
        sim.step(&mut jobs);
    }
    panic!("the robot did not dribble, so nothing was tested");
}

#[test]
fn a_robot_that_let_the_ball_go_is_not_stuck_at_it() {
    // The ball stops next to a robot that has just carried it as far as it may.
    for (robot, beside) in [(3, 0.0), (3, 90.0), (3, 180.0), (KEEPER, 90.0)] {
        let mut sim = Sim::new(9, 6, 0);
        sim.game(GameState::Running);
        let mut jobs = Jobs::inline();
        sim.step(&mut jobs);
        let position = sim.world.team(US).get(id(robot)).expect("on the field").position;
        let ball = position + Angle::from_deg(beside).to_vec() * 115.0;
        sim.put_ball(ball);
        let from = ball + Vec2::new(650.0, 0.0);
        sim.state.robots[robot].carry = Some(soccer::Carry { from, let_go_since: None });
        let mut freed = false;
        for _ in 0..200 {
            sim.step(&mut jobs);
            freed |= sim.state.robots[robot].carry.is_none_or(|carry| carry.from != from);
        }
        assert!(freed, "robot {robot} with the ball at {beside} degrees");
    }
}

#[test]
fn the_receiver_of_a_placement_pass_is_not_replaced() {
    testkit::for_seeds(10, |seed| {
        let mut sim = Sim::new(seed, 8, 0);
        sim.put_ball(Vec2::new(-2500.0, 1000.0));
        sim.game(GameState::Stop);
        sim.play(3.0, |_, _, _| {});
        sim.game(GameState::BallPlacement { team: US, target: Vec2::new(2500.0, -1000.0) });
        let mut receiver = None;
        sim.play(8.0, |_, out, time| {
            let slot = |role: &Option<Role>| matches!(role, Some(Role::BallPlacer { slot: 1 }));
            let now = out.roles.iter().position(slot);
            if time > 2.0 {
                assert_eq!(*receiver.get_or_insert(now), now, "seed {seed}: after {time} s");
            }
        });
    });
}

#[test]
fn with_three_robots_one_still_goes_for_the_ball() {
    testkit::for_seeds(5, |seed| {
        let mut sim = Sim::new(seed, 3, 0);
        sim.put_ball(Vec2::new(500.0, -1000.0));
        sim.game(GameState::Running);
        sim.play(2.0, |_, out, _| {
            let attacks = |role: &Role| matches!(role, Role::Attacker { .. });
            assert!(out.roles.iter().flatten().any(attacks), "seed {seed}: nobody is on the ball");
            assert!(out.roles.iter().flatten().any(|role| *role == Role::Goalie), "seed {seed}: no keeper");
        });
    });
}

#[test]
fn a_lone_field_robot_defends_after_its_own_free_kick() {
    // It may not touch the ball again, and there is nobody else to play it.
    let mut sim = Sim::new(5, 2, 0);
    sim.put_ball(Vec2::new(-1000.0, 1500.0));
    sim.game(GameState::Stop);
    sim.play(3.0, |_, _, _| {});
    sim.game(GameState::FreeKick { team: US });
    let start = sim.ball();
    let mut jobs = Jobs::inline();
    let mut defended = 0;
    for _ in 0..2000 {
        let out = sim.step(&mut jobs);
        if matches!(sim.world.referee.game, GameState::FreeKick { .. }) {
            if sim.ball().distance(start) > 50.0 {
                sim.game(GameState::Running);
            }
            continue;
        }
        let Some(kicker) = sim.state.restart_kicker else { continue };
        let role = out.roles[kicker.index()];
        assert!(matches!(role, Some(Role::Defender { .. })), "the kicker plays {role:?}");
        defended += 1;
    }
    assert!(defended > 0, "the free kick was never taken, so nothing was tested");
}

/// Where the ball lies for [`crossing`].
const BALL: Vec2 = Vec2::new(500.0, 3000.0);

/// A play whose two runners have ways of different lengths.
fn crossing() -> Play {
    let runner = |start: [f32; 2], run: &[[f32; 2]], after| Runner {
        start: start.into(),
        run: run.iter().map(|point| Vec2::from_array(*point)).collect(),
        after,
        ..Runner::default()
    };
    Play {
        name: "crossing".into(),
        area: Area { min: Vec2::ZERO, max: Vec2::new(2000.0, 4500.0) },
        ball: Ball { target: Vec2::new(3500.0, -500.0), lift: Lift::Flat, speed: 2500.0, ..Ball::default() },
        runners: [
            runner([500.0, -2500.0], &[[2000.0, -2500.0], [3500.0, -500.0]], After::Receive),
            runner([3000.0, 1500.0], &[[3500.0, 2200.0]], After::Stay),
        ]
        .into_iter()
        .collect(),
        ..Play::default()
    }
}

/// Stops the game with the ball at `ball` and our free kick announced, then gives it, with a
/// countdown of `seconds`, and lets the game run once the ball has moved. `check` sees every tick.
fn free_kick(sim: &mut Sim, ball: Vec2, seconds: f32, check: impl FnMut(&mut Sim, &Output)) {
    free_kick_with(sim, &mut Jobs::inline(), ball, seconds, check);
}

fn free_kick_with(
    sim: &mut Sim,
    jobs: &mut Jobs,
    ball: Vec2,
    seconds: f32,
    mut check: impl FnMut(&mut Sim, &Output),
) {
    sim.put_ball(ball);
    sim.game(GameState::Stop);
    sim.world.referee.next_command = Some(Command::FreeKick { team: US });
    for _ in 0..500 {
        let out = sim.step(jobs);
        check(sim, &out);
    }
    sim.game(GameState::FreeKick { team: US });
    sim.world.referee.next_command = None;
    for tick in 0..1500 {
        let kicking = matches!(sim.world.referee.game, GameState::FreeKick { .. });
        let left = Duration::from_secs_f32(seconds - tick as f32 * sim::DT.as_secs_f32());
        sim.world.referee.action_time_left = kicking.then_some(left);
        if kicking && sim.ball().distance(ball) > 50.0 {
            sim.game(GameState::Running);
        }
        let out = sim.step(jobs);
        check(sim, &out);
    }
}

/// The robot that has runner `slot` of the play.
fn runner_of(out: &Output, slot: u8) -> Option<usize> {
    out.roles.iter().position(|role| matches!(role, Some(Role::Runner { slot: other, .. }) if *other == slot))
}

#[test]
fn a_play_sends_ball_and_runners_to_the_same_place() {
    // On the side of the field that it is drawn for and on the other.
    for side in [1.0, -1.0] {
        testkit::for_seeds(5, |seed| {
            let mut sim = Sim::new(seed, 11, 0);
            let play = crossing();
            assert!(sim.cfg.plays.list.push(play));
            // What the kicker takes in this world, where every robot does at once what it is told.
            sim.cfg.script.kicker_delay = Duration::from_millis(150);
            let mirror = |at: Vec2| Vec2::new(at.x, at.y * side);
            let target = mirror(play.ball.target);
            let mut phases = vec![];
            let mut set_off = [None; 2];
            let mut receiver = None;
            let mut nearest = f32::MAX;
            let mut time = 0.0;
            free_kick(&mut sim, mirror(BALL), 10.0, |sim, out| {
                assert_sane(out, &sim.cfg);
                time += sim::DT.as_secs_f32();
                let phase = sim.state.script.phase();
                if phases.last() != Some(&phase) {
                    phases.push(phase);
                }
                if !matches!(phase, Phase::Idle | Phase::LineUp) {
                    for slot in 0..2 {
                        let Some(robot) = runner_of(out, slot) else { continue };
                        let start = mirror(play.runners[slot as usize].start);
                        let position = sim.world.team(US).get(id(robot)).expect("on the field").position;
                        if position.distance(start) > sim.cfg.script.ready_distance + 100.0 {
                            set_off[slot as usize].get_or_insert(time);
                        }
                    }
                }
                // Once the ball is on its way it may have become the attacker.
                receiver = runner_of(out, 0).or(receiver);
                if let Some(there) = receiver.and_then(|robot| sim.world.team(US).get(id(robot))) {
                    // It may meet the ball a little before the target.
                    if there.position.distance(target) < 700.0 {
                        nearest = nearest.min(there.position.distance(sim.ball()));
                    }
                }
            });
            let expected = [Phase::Idle, Phase::LineUp, Phase::Run, Phase::Kick, Phase::PlayOn, Phase::Idle];
            // It lines up from the first tick of the stop on.
            assert_eq!(phases, expected[1..], "seed {seed}");
            assert!(nearest < 100.0, "seed {seed}: ball and receiver came no closer than {nearest} mm");
            let first = set_off[0].expect("the one with the longer way sets off before the kick");
            let second = set_off[1].expect("the other one sets off too");
            assert!(second > first + 0.2, "seed {seed}: {set_off:?}");
        });
    }
}

#[test]
fn a_play_is_kicked_in_time_whatever_happens_to_its_runners() {
    // Nothing, a runner that is taken off the field in every tick of the line-up, down to a few
    // robots, one while running, and one that cannot get to its place.
    for trouble in 0..4 {
        testkit::for_seeds(3, |seed| {
            let mut sim = Sim::new(seed, 11, 0);
            assert!(sim.cfg.plays.list.push(crossing()));
            let mut kicked_with = None;
            free_kick(&mut sim, BALL, 5.0, |sim, out| {
                let phase = sim.state.script.phase();
                let bad = match trouble {
                    1 => phase == Phase::LineUp && sim.world.referee.action_time_left.is_some(),
                    2 => phase == Phase::Run,
                    3 => matches!(phase, Phase::LineUp | Phase::Run),
                    _ => false,
                };
                if let Some(robot) = runner_of(out, 0).filter(|_| bad) {
                    if trouble == 3 {
                        // Held where it is.
                        let robots = &mut sim.world.robots[US.index()];
                        robots.get_mut(id(robot)).expect("on the field").position = Vec2::new(-3000.0, 0.0);
                    } else {
                        sim.world.robots[US.index()].remove(id(robot));
                    }
                }
                if kicks(out) > 0 && kicked_with.is_none() {
                    kicked_with = sim.world.referee.action_time_left;
                }
            });
            let left = kicked_with.expect("somebody kicks");
            assert!(left > Duration::ZERO, "seed {seed}, trouble {trouble}: the time ran out");
            assert_eq!(
                sim.state.script.phase(),
                Phase::Idle,
                "seed {seed}, trouble {trouble}: it never ends"
            );
        });
    }
}

#[test]
fn the_next_free_kick_gets_a_play_of_its_own() {
    // The ball goes out in every phase of the first play, and the next free kick is on the other side.
    for phase in [Phase::LineUp, Phase::Run, Phase::Kick, Phase::PlayOn] {
        let mut sim = Sim::new(2, 11, 0);
        assert!(sim.cfg.plays.list.push(crossing()));
        let mut jobs = Jobs::inline();
        sim.put_ball(BALL);
        sim.game(GameState::FreeKick { team: US });
        for _ in 0..1000 {
            if sim.state.script.phase() == phase {
                break;
            }
            if sim.ball().distance(BALL) > 50.0 && sim.world.referee.game != GameState::Running {
                sim.game(GameState::Running);
            }
            sim.step(&mut jobs);
        }
        assert_eq!(sim.state.script.phase(), phase);
        let other = Vec2::new(BALL.x, -BALL.y);
        let mut aims = None;
        free_kick(&mut sim, other, 5.0, |sim, out| {
            let kicker = out.roles.iter().find_map(|role| match role {
                Some(Role::CircleBall { target, kick }) if *kick != Kick::None => Some(*target),
                _ => None,
            });
            if let Some(target) = kicker.filter(|_| aims.is_none()) {
                aims = Some((target, sim.world.referee.action_time_left));
            }
        });
        let (target, left) = aims.expect("the second one is kicked too");
        let drawn = crossing().ball.target;
        assert_eq!(target, Vec2::new(drawn.x, -drawn.y), "{phase:?}");
        assert!(left.is_some_and(|left| left > Duration::ZERO), "{phase:?}");
    }
}

#[test]
fn a_ball_that_is_no_pass_is_not_left_alone() {
    // How the ball lies 100 ms after it came into play: kicked as it should be, hardly moved, or on
    // its way to nobody.
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Ball {
        Passed,
        Pushed,
        Deflected,
        Theirs,
    }
    for ball in [Ball::Passed, Ball::Pushed, Ball::Deflected, Ball::Theirs] {
        let mut sim = Sim::new(3, 11, 1);
        assert!(sim.cfg.plays.list.push(crossing()));
        let mut since: Option<f32> = None;
        let (mut left_alone, mut ended) = (0.0, None);
        free_kick(&mut sim, BALL, 5.0, |sim, out| {
            if sim.world.referee.game != GameState::Running {
                return;
            }
            let time = since.map_or(0.0, |time| time + sim::DT.as_secs_f32());
            let begins = |at: f32| time >= at && since.is_none_or(|before| before < at);
            if begins(0.1) && matches!(ball, Ball::Pushed | Ball::Deflected) {
                sim.put_ball(BALL + Vec2::new(0.0, 60.0));
                if ball == Ball::Deflected {
                    sim.kick_ball(Vec2::new(-1000.0, 1000.0));
                }
            }
            if begins(0.5) && ball == Ball::Theirs {
                sim.put_ball(BALL);
                let robots = &mut sim.world.robots[THEM.index()];
                robots.iter_mut().for_each(|(_, robot)| robot.position = BALL + Vec2::new(120.0, 0.0));
            }
            since = Some(time);
            if !out.roles.iter().any(|role| matches!(role, Some(Role::Attacker { .. }))) {
                left_alone = time;
            }
            if sim.state.script.phase() == Phase::Idle {
                ended.get_or_insert(time);
            }
        });
        let ended = ended.expect("it ends");
        match ball {
            Ball::Passed => assert!(left_alone > 0.6, "two go for one pass after {left_alone} s"),
            Ball::Pushed | Ball::Deflected => assert!(left_alone < 0.5, "{ball:?} for {left_alone} s"),
            Ball::Theirs => assert!(ended < 0.6, "it goes on for {ended} s"),
        }
    }
}

#[test]
fn a_runner_that_had_to_kick_does_not_run_on() {
    // The keeper, two defenders, the kicker and the two runners: when the kicker goes, a runner has
    // to kick, and may not touch the ball after that.
    testkit::for_seeds(5, |seed| {
        let mut sim = Sim::new(seed, 6, 0);
        assert!(sim.cfg.plays.list.push(crossing()));
        let mut gone = false;
        free_kick(&mut sim, BALL, 5.0, |sim, out| {
            let kicker = out.roles.iter().position(|role| matches!(role, Some(Role::CircleBall { .. })));
            if let Some(kicker) = kicker.filter(|_| !gone && sim.state.script.phase() == Phase::Run) {
                sim.world.robots[US.index()].remove(id(kicker));
                gone = true;
            }
            if let Some(kicker) = sim.state.restart_kicker {
                let role = out.roles[kicker.index()];
                assert!(!matches!(role, Some(Role::Runner { .. })), "seed {seed}: {role:?}");
            }
        });
        assert!(gone);
    });
}

#[test]
fn runners_line_up_by_the_rules() {
    // A play that would have them stand beside the ball, which the rules only allow the moment it
    // is ours.
    testkit::for_seeds(3, |seed| {
        let mut sim = Sim::new(seed, 11, 11);
        let mut play = crossing();
        play.runners[0].start = BALL + Vec2::new(250.0, 0.0);
        assert!(sim.cfg.plays.list.push(play));
        let radius = sim.world.field.robot_radius;
        let mut ticks = 0;
        free_kick(&mut sim, BALL, 10.0, |sim, out| {
            if sim.world.referee.game != GameState::Stop {
                return;
            }
            ticks += 1;
            assert_eq!(kicks(out), 0, "seed {seed}");
            assert!(runner_of(out, 0).is_some() || ticks < 2, "seed {seed}: nobody lines up");
            for (id, robot) in sim.ours().filter(|_| ticks > 400) {
                let gap = robot.position.distance(BALL) - radius;
                assert!(gap >= 500.0, "seed {seed}: robot {id} is {gap} mm from the ball in a stop");
            }
        });
    });
}

#[test]
fn a_free_kick_is_not_ours_to_script_when_it_is_theirs() {
    let mut sim = Sim::new(4, 11, 11);
    assert!(sim.cfg.plays.list.push(crossing()));
    sim.put_ball(BALL);
    sim.world.referee.next_command = Some(Command::FreeKick { team: THEM });
    for game in [GameState::Stop, GameState::FreeKick { team: THEM }, GameState::Running] {
        sim.game(game);
        sim.play(1.0, |sim, _, _| assert_eq!(sim.state.script.phase(), Phase::Idle, "{game:?}"));
    }
}
