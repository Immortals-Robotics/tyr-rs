//! The cost of simulating a full match: 22 robots that drive, turn and dribble.

use base::msg::{Commands, Dribbler, RobotCommand};
use base::{Angle, Duration, RobotId, TeamColor, Timestamp, Vec2};
use sim::adapter::{self, Input, Link, Output, Sim};
use sim::field::Division;
use sim::{SimConfig, World};

/// Commands that keep the drive model, the contacts and the dribblers busy.
fn commands(team: TeamColor, tick: i64) -> Commands {
    let mut commands = Commands { team, ..Commands::default() };
    for id in RobotId::all().take(11) {
        let phase = Angle::from_rad(tick as f32 * 0.007 + id.index() as f32);
        let command = RobotCommand {
            halt: false,
            velocity: phase.to_vec() * 1500.0,
            target_angle: phase,
            dribbler: Some(Dribbler { speed: 4000.0, force: 5.0 }),
            ..RobotCommand::HALT
        };
        commands.robots.insert(id, command);
    }
    commands
}

fn main() {
    let mut sim = Sim::new(World::new(SimConfig::default(), Division::A), Timestamp::ZERO);
    let mut out = Output::default();
    let link = Link::default();
    let mut tick = 0;
    // One tick of the AI: commands for both teams, then 10 ms of physics and cameras.
    testkit::bench("10 ms, 22 robots", || {
        tick += 1;
        let commands = TeamColor::BOTH.map(|team| commands(team, tick));
        let input = Input { until: Timestamp::ZERO + Duration::from_millis(10 * tick), commands: &commands };
        adapter::step(&mut sim, &input, &link, &mut out);
        out.frames.len()
    });
    let position = Vec2::new(100.0, 200.0);
    testkit::bench("truth, 22 robots", || {
        sim.place_ball(position, Vec2::ZERO);
        sim.truth()
    });
}
