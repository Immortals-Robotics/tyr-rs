# Reference data from TyrSharp

Inputs and outputs of TyrSharp's own trajectory, obstacle map and planner code at commit
568d84c, for `tests/parity.rs`. `tap.patch` adds the `NavTap` project that wrote them, and
makes the planner draw its random numbers from a C# copy of `base::rng::Rng`.

The files here are the beginning of what the tap writes (it writes 3200 trajectories, 300
maps and 3000 plans): the first 800 random trajectories and all 200 special ones, the first
80 maps, the first 800 plans.

## Format

- Text, one record per line, tokens separated by one space. Lines that start with `#` give the
  columns, the field and the TyrSharp config in force.
- Floats are `f32` in the shortest form that reads back the same. `inf` stands for C#'s
  `float.MaxValue` where a time does not exist.
- Units are mm, mm/s, mm/s² and s. Flags are `1` or `0`.
- Field: half length 6000, half width 4500, 700 to the walls on all sides, robot radius 90.
- Obstacles: `c x y r kind` is a circle, `r minx miny maxx maxy kind` a rectangle; `kind` is
  `P` (physical) or `V` (virtual).

Below, `->` separates inputs from outputs. It is not in the files.

### traj.txt

`kind s0x s0y v0x v0y s1x s1y speed acc -> durx dury`, then four groups `px py vx vy` at 0.25,
0.5, 0.75 and 1 times `max(durx, dury)`.

`TrajectoryBangBang.Make2D(s0, v0, s1, profile)`; the durations are those of the two axes.
`kind`: `r` random, `x` target on the same x with no speed along x, `y` the same for y, `e`
target equal to the start, `f` start faster than the profile allows.

### map.txt

    M margin count                                                         then `count` obstacles
    I px py margin mask -> hit                                             Map.Inside
    S ax ay bx by mask -> hit                                              Map.CollisionDetect
    T s0x s0y v0x v0y s1x s1y speed acc look mask -> tend hc hct rf rft
    C s0x s0y v0x v0y p1x p1y cut s2x s2y speed acc look mask -> tend hc hct rf rft

- `mask`: `A` all obstacles, `P` physical ones only.
- `T` is a trajectory from `s0` to `s1`. `C` is a chained one: to `p1`, left at `cut` for `s2`.
- `hc hct` is `Map.HasCollision`, `rf rft` is `Map.ReachFree`: a flag and a time.
- `tend` is the C# `EndTime`, the smaller of the two axes' durations.

### plan.txt

    Q index margin sx sy vx vy tx ty speed acc itx ity lfx lfy count       then `count` obstacles
    R outx outy itx ity lfx lfy s0 s1 s2 s3 branch startin targetin

- `Q` is one `Planner.Plan(s, v, t)` on a new map and planner. `it` is the planner's
  `_intermediateTarget` and `lf` its `_lastNearestFree`; a missing point is `- -`.
- The planner's generator starts as `Rng::stream(1000, index)`.
- `R` is the point returned, the two planner fields afterwards, the four state words of the
  generator afterwards, the branch taken (`direct` or `detour`) and whether the start and the
  target were inside an obstacle.

## Making it again

On Ubuntu 24.04, x64:

    apt-get update && apt-get install -y dotnet-sdk-10.0
    git clone <TyrSharp> tap && cd tap && git checkout 568d84c
    git apply <this directory>/tap.patch
    dotnet build NavTap -c Release
    dotnet artifacts/bin/NavTap/release/NavTap.dll Data/config.toml <output directory>

The patch also pins `Microsoft.CodeAnalysis.CSharp` to 5.0.0, which that SDK needs. The data
here came from .NET SDK 10.0.116 with glibc 2.39. `MathF.Sin` and `MathF.Cos` come from the C
library, so another platform can give other last bits.
