//! `tyr try`: one free kick with one play, in the simulator.
//!
//! Blue takes it, since blue attacks +x like the play is drawn, and yellow plays against it with
//! the same AI. The game is stopped with the free kick announced, so that both teams get into
//! place, then it is given, and the run goes on for a while after the kick.

use std::fmt;
use std::path::PathBuf;

use base::field::{Division, FieldGeometry};
use base::{Duration, FixedVec, RobotId, TeamColor, Timestamp, Vec2};
use jobs::Jobs;
use playbook::{Fault, MAX_RUNNERS, Play, faults, free_kick_spot, letter};
use record::store::SegmentSize;
use soccer::role::Role;

use crate::shell_cfg::Cfg;
use crate::simdrive::{
    Event, RefereeOrder, Run, START, Scenario, events, line_up, start, start_recorded, step, truth,
};

pub const TEAM: TeamColor = TeamColor::Blue;
/// How many robots a team has at most.
pub const MOST_ROBOTS: u8 = 11;

/// How long the game is stopped before the free kick: enough to get anywhere at the speed of a stop.
const STOP: Duration = Duration::from_secs(9);
/// The ball is in play once it has moved this far.
const IN_PLAY: f32 = 50.0;
/// The time for a free kick in division A.
const ACTION_TIME: Duration = Duration::from_secs(5);
/// How long the run goes on after the kick.
const AFTER_KICK: Duration = Duration::from_secs(5);
/// How long after the kick the ball can still come to its target.
const ARRIVAL: Duration = Duration::from_secs(4);

#[derive(Clone, Debug)]
pub struct Options {
    /// Its playbook does not matter.
    pub cfg: Cfg,
    pub play: Play,
    /// Where the free kick is, but for what the rules move it. `None` is the middle of the play's area.
    pub ball: Option<Vec2>,
    pub opponents: u8,
    pub seed: u32,
    /// The directory for the session, if it is to be recorded, and the time of today.
    pub record: Option<(PathBuf, Timestamp)>,
}

#[derive(Debug)]
pub enum Error {
    /// The play is never chosen on this field.
    Faulty(Fault),
    /// The play is not meant for a ball there.
    BallElsewhere(Vec2),
    Recording(record::store::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Faulty(fault) => write!(f, "the play cannot be used: {fault}"),
            Self::BallElsewhere(ball) => {
                write!(f, "the play is not for a ball at ({:.0}, {:.0})", ball.x, ball.y)
            }
            Self::Recording(error) => write!(f, "cannot record: {error}"),
        }
    }
}

/// How it went. Its text is for people.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Report {
    /// The directory of the recording.
    pub session: Option<PathBuf>,
    /// Where the free kick was.
    pub ball: Vec2,
    /// From when the free kick was given until the ball was kicked.
    pub kicked: Option<Duration>,
    /// The ball went into play without a kick: the kicker ran into it.
    pub pushed: bool,
    pub arrival: Option<Arrival>,
    /// The first robot that touched the ball after the kicker, and when, counted from the kick.
    pub first_touch: Option<(TeamColor, RobotId, Duration)>,
    /// The team that scored, and when, counted from the kick.
    pub goal: Option<(TeamColor, Duration)>,
}

/// The moment at which the ball was nearest to its target.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Arrival {
    /// Since the kick.
    pub after: Duration,
    /// How far from the target the ball was, mm.
    pub miss: f32,
    /// How far each runner was from the end of its run, mm. `None` without a robot.
    pub runners: FixedVec<Option<f32>, MAX_RUNNERS>,
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "Free kick at ({:.0}, {:.0})", self.ball.x, self.ball.y)?;
        let Some(kicked) = self.kicked else { return write!(f, "Nobody took it") };
        let how = if self.pushed { "Pushed into play without a kick" } else { "Kicked" };
        write!(f, "{how} {:.1} s after it was given", kicked.as_secs_f32())?;
        if let Some(arrival) = &self.arrival {
            let (after, miss) = (arrival.after.as_secs_f32(), arrival.miss);
            write!(f, "\nThe ball came within {miss:.0} mm of its target after {after:.1} s")?;
            for (slot, distance) in arrival.runners.iter().enumerate() {
                match distance {
                    Some(mm) => {
                        write!(f, "\nRunner {} was {mm:.0} mm from its end then", letter(slot as u8))?
                    }
                    None => write!(f, "\nNo robot was runner {}", letter(slot as u8))?,
                }
            }
        }
        match self.first_touch {
            Some((team, robot, after)) => {
                let whose = if team == TEAM { "our" } else { "their" };
                write!(f, "\nFirst touch: {whose} robot {robot}, after {:.1} s", after.as_secs_f32())?;
            }
            None => write!(f, "\nNobody else touched the ball")?,
        }
        match self.goal {
            Some((team, after)) if team == TEAM => write!(f, "\nGoal after {:.1} s", after.as_secs_f32()),
            Some(_) => write!(f, "\nOwn goal"),
            None => write!(f, "\nNo goal"),
        }
    }
}

/// Where the free kick is when nobody says: near the middle of the part of the area that is on the
/// field.
pub fn default_ball(play: &Play, field: &FieldGeometry) -> Vec2 {
    let lines = field.playing_area(0.0);
    let low = play.area.min.max(Vec2::new(lines.min.x, 0.0));
    free_kick_spot(field, (low + play.area.max.min(lines.max)) * 0.5)
}

pub fn run(options: &Options, jobs: Jobs) -> Result<Report, Error> {
    let field = FieldGeometry::DIVISION_A;
    if let Some(fault) = faults(&options.play, &field).iter().next() {
        return Err(Error::Faulty(*fault));
    }
    let ball = options.ball.map_or(default_ball(&options.play, &field), |ball| free_kick_spot(&field, ball));
    if !options.play.covers(ball) {
        return Err(Error::BallElsewhere(ball));
    }

    let mut scenario = Scenario::seeded(options.seed);
    scenario.cfg = options.cfg;
    scenario.cfg.shell.seed = options.seed;
    scenario.cfg.soccer.plays.enabled = true;
    // The only one, so that it is chosen.
    scenario.cfg.soccer.plays.list = [Play { weight: 1.0, ..options.play }].into_iter().collect();
    scenario.robots = line_up(Division::A, MOST_ROBOTS);
    let opponents = &mut scenario.robots[TEAM.opposite().index()];
    (options.opponents.into()..MOST_ROBOTS.into()).for_each(|robot| {
        opponents.remove(RobotId::from_index(robot));
    });
    scenario.ball = Some(ball);
    scenario.referee = vec![
        (Duration::ZERO, RefereeOrder::FreeKickNext(TEAM)),
        (Duration::ZERO, RefereeOrder::Stop),
        (Duration::ZERO, RefereeOrder::ActionTime(Some(ACTION_TIME))),
        (STOP, RefereeOrder::FreeKick(TEAM)),
    ];
    scenario.duration = STOP + ACTION_TIME + AFTER_KICK;

    let play = options.play.facing(ball);
    Ok(match &options.record {
        None => watch(&mut start(&scenario, jobs), &play),
        Some((root, created)) => {
            let size = SegmentSize::default();
            let (mut run, recorder, session) =
                start_recorded(&scenario, jobs, root, *created, size).map_err(Error::Recording)?;
            let report = watch(&mut run, &play);
            drop(run);
            recorder.stop().1.map_err(Error::Recording)?;
            Report { session: Some(session), ..report }
        }
    })
}

/// Runs to the end, or until some time after the kick.
fn watch(run: &mut Run, play: &Play) -> Report {
    let given = START + STOP;
    let mut report = Report { ball: truth(run).ball.position.truncate(), ..Report::default() };
    let (mut kicked_at, mut kicker) = (None, None);
    // Who has each runner, or had it last.
    let mut robots = [None; MAX_RUNNERS];
    while kicked_at.is_none_or(|kick| run.now < kick + AFTER_KICK) && step(run) {
        for (id, role) in run.roles[TEAM.index()].iter().flat_map(|roles| roles.robots.iter()) {
            match *role {
                Role::Runner { slot, .. } => robots[usize::from(slot)] = Some(id),
                Role::CircleBall { .. } if kicked_at.is_none() => kicker = Some(id),
                _ => {}
            }
        }
        let now = run.now;
        for event in events(run) {
            match (*event, kicked_at) {
                (Event::Kick { team: TEAM, robot, .. }, None) if now > given => {
                    report.kicked = Some(now - given);
                    kicked_at = Some(now);
                    kicker = Some(robot);
                }
                (Event::Touch { team, robot }, Some(kick)) if (team, Some(robot)) != (TEAM, kicker) => {
                    report.first_touch.get_or_insert((team, robot, now - kick));
                }
                (Event::Goal { conceding }, Some(kick)) => {
                    report.goal.get_or_insert((conceding.opposite(), now - kick));
                }
                _ => {}
            }
        }
        let ball = truth(run).ball.position.truncate();
        if kicked_at.is_none() && now > given && ball.distance(report.ball) > IN_PLAY {
            (report.pushed, report.kicked, kicked_at) = (true, Some(now - given), Some(now));
        }
        let Some(kick) = kicked_at.filter(|kick| now <= *kick + ARRIVAL) else { continue };
        let truth = truth(run);
        let miss = truth.ball.position.truncate().distance(play.ball.target);
        if report.arrival.as_ref().is_none_or(|arrival| miss < arrival.miss) {
            let distance = |(runner, robot): (&playbook::Runner, &Option<RobotId>)| {
                let state = truth.robots[TEAM.index()].get((*robot)?)?;
                Some(state.position.distance(runner.end()))
            };
            let runners = play.runners.iter().zip(&robots).map(distance).collect();
            report.arrival = Some(Arrival { after: now - kick, miss, runners });
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(play: Play) -> Options {
        Options { cfg: Cfg::default(), play, ball: None, opponents: 0, seed: 1, record: None }
    }

    #[test]
    fn a_play_that_cannot_be_used_is_refused() {
        let mut play = Play::default();
        let elsewhere = Options { ball: Some(Vec2::new(-1000.0, 0.0)), ..options(play) };
        assert!(matches!(run(&elsewhere, Jobs::inline()), Err(Error::BallElsewhere(_))));
        play.ball.target.x = 9000.0;
        let error = run(&options(play), Jobs::inline()).unwrap_err();
        assert!(matches!(error, Error::Faulty(Fault::TargetOutside)), "{error}");
    }
}
