//! Which robot plays which role: the assignment that costs least overall.
//!
//! Every pairing of a role and a robot has a cost in seconds, weighted by how important the
//! role is. A role that stays empty costs a fixed penalty when it is required and nothing
//! when it is only desired. The Hungarian method finds the cheapest complete assignment.

use base::{FixedVec, MAX_ROBOTS, RobotId};

use crate::ctx::Ctx;
use crate::know::Know;
use crate::plays::Formation;
use crate::role::Role;

/// A pairing that cannot be: larger than any sum of real costs, small enough to add up
/// without losing the real ones.
const IMPOSSIBLE: f64 = 1e9;

/// The outcome for one tick.
#[derive(Clone, Copy, Debug, Default)]
pub struct Assignment {
    /// By robot id. `None` for a robot with nothing to do.
    pub roles: [Option<Role>; MAX_ROBOTS],
    /// Required roles nobody could take.
    pub unfilled: FixedVec<Role, MAX_ROBOTS>,
}

/// Gives the roles of `formation` to the robots in `robots`, a mask by robot id. The roles a
/// robot had last tick are in `ctx.roles`, and keeping one is a little cheaper than taking
/// it over.
pub fn solve(ctx: &Ctx<'_>, know: &Know, formation: &Formation, robots: u16) -> Assignment {
    let mut out = Assignment::default();
    let unfilled_penalty = ctx.cfg.unfilled_penalty.as_secs_f64();

    // The goalkeeper is whoever the referee says, and that robot plays nothing else.
    let keeper = ctx.our_keeper();
    let keeper_role = formation.roles.iter().position(|role| matches!(role, Role::Goalie));
    let keeper_here = keeper.filter(|id| robots & (1 << id.index()) != 0 && ctx.own().contains(*id));
    if let Some(index) = keeper_role {
        match keeper_here {
            Some(id) => out.roles[id.index()] = Some(Role::Goalie),
            None => {
                let _ = out.unfilled.push(Role::Goalie);
            }
        }
        debug_assert!(index < formation.required, "the goalkeeper is always required");
    }

    let mut field_robots: FixedVec<RobotId, MAX_ROBOTS> = FixedVec::new();
    for id in ctx.own().ids() {
        if robots & (1 << id.index()) != 0 && Some(id) != keeper {
            let _ = field_robots.push(id);
        }
    }
    // The roles in their order, without the goalkeeper's. `required` of them are required.
    let mut roles: FixedVec<Role, MAX_ROBOTS> = FixedVec::new();
    let mut required = 0;
    for (index, role) in formation.roles.iter().enumerate() {
        if matches!(role, Role::Goalie) {
            continue;
        }
        if roles.push(*role) && index < formation.required {
            required += 1;
        }
    }

    let size = roles.len().max(field_robots.len());
    if size == 0 {
        return out;
    }

    // Rows are roles, columns are robots. Rows and columns past the real ones stand for
    // "no role" and "no robot".
    let mut costs = [[0.0_f64; MAX_ROBOTS]; MAX_ROBOTS];
    for (row, role) in roles.iter().enumerate() {
        for (column, id) in field_robots.iter().enumerate() {
            costs[row][column] = pairing_cost(ctx, know, role, *id);
        }
        let empty = if row < required { role.importance() as f64 * unfilled_penalty } else { 0.0 };
        for cost in &mut costs[row][field_robots.len()..size] {
            *cost = empty;
        }
    }

    let columns = hungarian(&costs, size);
    for (row, role) in roles.iter().enumerate() {
        let column = columns[row];
        let robot = field_robots.get(column).filter(|_| costs[row][column] < IMPOSSIBLE);
        match robot {
            Some(id) => {
                out.roles[id.index()] = Some(*role);
            }
            None if row < required => {
                let _ = out.unfilled.push(*role);
            }
            None => {}
        }
    }
    out
}

/// Weighted seconds for robot `id` to play `role`.
fn pairing_cost(ctx: &Ctx<'_>, know: &Know, role: &Role, id: RobotId) -> f64 {
    let Some(me) = ctx.me(id) else { return IMPOSSIBLE };
    let Some(mut seconds) = role.cost(ctx, know, &me) else { return IMPOSSIBLE };
    if !seconds.is_finite() {
        return IMPOSSIBLE;
    }
    let had_it = ctx.roles[id.index()].is_some_and(|previous| previous.key() == role.key());
    if had_it {
        seconds = (seconds - role.stickiness(ctx)).max(0.0);
    }
    (role.importance() * seconds.max(0.0)) as f64
}

/// The column of each of the first `n` rows in the assignment of rows to columns that has
/// the smallest sum of `costs`. Every cost must be finite.
///
/// The classic O(n³) method with potentials, rows added one at a time. Row and column 0 of
/// the working arrays stand for "none".
fn hungarian(costs: &[[f64; MAX_ROBOTS]; MAX_ROBOTS], n: usize) -> [usize; MAX_ROBOTS] {
    const M: usize = MAX_ROBOTS + 1;
    let n = n.min(MAX_ROBOTS);
    let mut row_potential = [0.0_f64; M];
    let mut column_potential = [0.0_f64; M];
    // The row that has each column, 1-based.
    let mut row_of = [0_usize; M];
    let mut way = [0_usize; M];

    for row in 1..=n {
        row_of[0] = row;
        let mut least = [f64::INFINITY; M];
        let mut used = [false; M];
        let mut column = 0;
        loop {
            used[column] = true;
            let current_row = row_of[column];
            let mut delta = f64::INFINITY;
            let mut next = 0;
            for j in 1..=n {
                if used[j] {
                    continue;
                }
                let reduced =
                    costs[current_row - 1][j - 1] - row_potential[current_row] - column_potential[j];
                if reduced < least[j] {
                    least[j] = reduced;
                    way[j] = column;
                }
                if least[j] < delta {
                    delta = least[j];
                    next = j;
                }
            }
            for j in 0..=n {
                if used[j] {
                    row_potential[row_of[j]] += delta;
                    column_potential[j] -= delta;
                } else {
                    least[j] -= delta;
                }
            }
            column = next;
            if row_of[column] == 0 {
                break;
            }
        }
        while column != 0 {
            let previous = way[column];
            row_of[column] = row_of[previous];
            column = previous;
        }
    }

    let mut column_of = [0; MAX_ROBOTS];
    for column in 1..=n {
        if row_of[column] != 0 {
            column_of[row_of[column] - 1] = column - 1;
        }
    }
    column_of
}

#[cfg(test)]
mod tests {
    use base::rng::Rng;

    use super::*;

    fn total(costs: &[[f64; MAX_ROBOTS]; MAX_ROBOTS], columns: &[usize]) -> f64 {
        columns.iter().enumerate().map(|(row, column)| costs[row][*column]).sum()
    }

    /// The cheapest assignment by trying every one.
    fn brute_force(costs: &[[f64; MAX_ROBOTS]; MAX_ROBOTS], n: usize) -> f64 {
        fn go(
            costs: &[[f64; MAX_ROBOTS]; MAX_ROBOTS],
            n: usize,
            row: usize,
            used: u32,
            sum: f64,
            best: &mut f64,
        ) {
            if row == n {
                *best = best.min(sum);
                return;
            }
            for column in 0..n {
                if used & (1 << column) == 0 {
                    go(costs, n, row + 1, used | (1 << column), sum + costs[row][column], best);
                }
            }
        }
        let mut best = f64::INFINITY;
        go(costs, n, 0, 0, 0.0, &mut best);
        best
    }

    #[test]
    fn hungarian_finds_the_cheapest_assignment() {
        let seed = 7;
        let mut rng = Rng::new(seed);
        for case in 0..300 {
            let n = 1 + case % 7;
            let mut costs = [[0.0; MAX_ROBOTS]; MAX_ROBOTS];
            for row in costs.iter_mut().take(n) {
                for cost in row.iter_mut().take(n) {
                    // Few distinct values, so ties are common, and now and then a pairing
                    // that cannot be.
                    *cost = if rng.below(10) == 0 { IMPOSSIBLE } else { rng.below(8) as f64 };
                }
            }
            let columns = hungarian(&costs, n);
            let mut seen = 0_u32;
            for column in &columns[..n] {
                assert!(*column < n, "seed {seed} case {case}");
                seen |= 1 << column;
            }
            assert_eq!(seen.count_ones() as usize, n, "seed {seed} case {case}: a column is used twice");
            let found = total(&costs, &columns[..n]);
            let best = brute_force(&costs, n);
            assert!((found - best).abs() < 1e-6, "seed {seed} case {case}: {found} instead of {best}");
        }
    }

    #[test]
    fn hungarian_handles_a_full_team() {
        let mut rng = Rng::new(3);
        let mut costs = [[0.0; MAX_ROBOTS]; MAX_ROBOTS];
        for row in &mut costs {
            for cost in row {
                *cost = rng.range(0.0, 10.0) as f64;
            }
        }
        let columns = hungarian(&costs, MAX_ROBOTS);
        let mut sorted = columns;
        sorted.sort_unstable();
        assert!(sorted.iter().copied().eq(0..MAX_ROBOTS));
        // No swap of two robots makes it cheaper.
        for a in 0..MAX_ROBOTS {
            for b in a + 1..MAX_ROBOTS {
                let now = costs[a][columns[a]] + costs[b][columns[b]];
                let swapped = costs[a][columns[b]] + costs[b][columns[a]];
                assert!(now <= swapped + 1e-9, "rows {a} and {b}");
            }
        }
    }

    use base::Vec2;

    use crate::know;
    use crate::plays::Formation;
    use crate::testing::{Scene, id};

    fn solve_for(scene: &Scene, formation: &Formation, robots: u16) -> Assignment {
        let ctx = scene.ctx();
        let know = know::update(&mut know::Memory::default(), &ctx, robots.count_ones() as usize, true);
        solve(&ctx, &know, formation, robots)
    }

    fn formation(required: &[Role], desired: &[Role]) -> Formation {
        let mut formation = Formation::default();
        assert!(formation.roles.extend_from_slice(required) == required.len());
        assert!(formation.roles.extend_from_slice(desired) == desired.len());
        formation.required = required.len();
        formation
    }

    fn waiter(slot: u8, x: f32, y: f32) -> Role {
        Role::Waiter { slot, target: Vec2::new(x, y), look_at: None }
    }

    #[test]
    fn only_the_referees_keeper_keeps_the_goal() {
        let mut scene = Scene::new();
        scene.world.referee.goalkeepers[scene.ctx().team.index()] = Some(id(4));
        // Robot 2 stands in the goal, the keeper far from it.
        scene.us(2, -5900.0, 0.0);
        scene.us(4, 3000.0, 2000.0);
        let roles = formation(&[Role::Goalie, waiter(0, 3000.0, 2000.0)], &[]);
        let out = solve_for(&scene, &roles, 0b1_0100);
        assert_eq!(out.roles[4], Some(Role::Goalie));
        assert_eq!(out.roles[2], Some(waiter(0, 3000.0, 2000.0)));
        assert!(out.unfilled.is_empty());

        // The keeper is not the AI's to command: the role stays empty, whoever stands near.
        let out = solve_for(&scene, &roles, 0b0_0100);
        assert_eq!(out.unfilled.as_slice(), [Role::Goalie]);
        assert_eq!(out.roles[2], Some(waiter(0, 3000.0, 2000.0)));
        assert_eq!(out.roles[4], None);
    }

    #[test]
    fn required_roles_come_before_desired_ones_and_the_rest_is_reported() {
        let required = [waiter(0, 0.0, 0.0), waiter(1, 1000.0, 0.0), waiter(2, 2000.0, 0.0)];
        // Every robot stands on the desired role's place, which must not tempt the solver.
        let desired = [waiter(3, -3000.0, 0.0)];
        let roles = formation(&required, &desired);
        for robots in 0..=5_usize {
            let mut scene = Scene::new();
            for robot in 0..robots {
                scene.us(robot + 1, -3000.0, 200.0 * robot as f32);
            }
            let mask = ((1_u16 << robots) - 1) << 1;
            let out = solve_for(&scene, &roles, mask);
            let given = |role: &Role| out.roles.iter().flatten().filter(|other| *other == role).count();
            let filled = required.iter().filter(|role| given(role) == 1).count();
            assert_eq!(filled, robots.min(3), "{robots} robots");
            assert_eq!(out.unfilled.len(), 3 - robots.min(3), "{robots} robots");
            assert_eq!(given(&desired[0]), usize::from(robots > 3), "{robots} robots");
            assert_eq!(out.roles.iter().flatten().count(), robots.min(4), "{robots} robots");
        }
    }

    #[test]
    fn a_robot_keeps_its_role_against_one_that_is_a_little_nearer() {
        let role = waiter(0, 0.0, 0.0);
        let roles = formation(&[], &[role]);
        // Robot 1 has the role and is `behind` mm farther from its place than robot 2.
        let holder = |behind: f32| {
            let mut scene = Scene::new();
            scene.us(1, -2000.0 - behind, 0.0);
            scene.us(2, 2000.0, 0.0);
            scene.roles[1] = Some(role);
            let out = solve_for(&scene, &roles, 0b110);
            out.roles.iter().position(|given| *given == Some(role)).expect("somebody waits")
        };
        // The bonus is 200 ms of driving.
        assert_eq!(holder(50.0), 1);
        assert_eq!(holder(300.0), 1);
        assert_eq!(holder(1500.0), 2);
        // The same with the roles' parameters changed in between, as they do every tick.
        let mut scene = Scene::new();
        scene.us(1, -2300.0, 0.0);
        scene.us(2, 2000.0, 0.0);
        scene.roles[1] = Some(waiter(0, 40.0, -30.0));
        assert_eq!(solve_for(&scene, &roles, 0b110).roles[1], Some(role));
    }
}
