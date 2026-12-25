# base: numerics

All TyrSharp paths are at commit 568d84c.

### Kick direction from a fit of y on x
- Kind: bug
- TyrSharp: `Vision/Util/BallHelpers.cs:48` with `Common/Math/LinearRegressionLineEstimator.cs:62`,
  called from `StraightKickFixedDirectionNonlinearFitter.cs:41`,
  `StraightKickFixedDirectionLinearFitter.cs:23`, `RedirectKickSpinAwareFitter.cs:108` and
  `DirectKickEstimator.cs:270`
- What C# does: fits `y = m x + b` to the ball's positions, which treats x as exact, and takes the
  direction from the first and last x. For a kick along y the x values are only noise, so the
  direction is arbitrary, and with equal x values there is no direction at all.
- What Rust does: one fit for every kick direction, `numeric::line::fit_line`, by orthogonal
  regression. TyrSharp has that fit too (`GetKickDirection`), but uses it elsewhere.
- Test: `base::numeric::line::tests::a_kick_along_y_is_as_good_as_one_along_x` (30 samples over
  580 mm with up to 2 mm of noise: C# is off by more than 90°, Rust by less than 0.5°)
- Parity: mask kick directions, and the kicks solved from them, for kicks steeper than about 45°.
  Shallower ones differ by the noise.

### Direction of points that have none
- Kind: bug
- TyrSharp: `Common/Math/OrthogonalRegressionLineEstimator.cs:110`
- What C# does: answers +x when the points spread equally in every direction.
- What Rust does: `fit_line` returns `None`.
- Test: `base::numeric::line::tests::refuses_points_without_a_direction`
- Parity: none in practice

### Heading filter turns the long way at a camera change
- Kind: bug
- TyrSharp: `Vision/Tracking/RobotTracker.cs:76` and `:128`
- What C# does: unwraps a measured heading by counting jumps between two consecutive measurements.
  A tracker created from the merged robot starts at the merged heading and with a count of zero, so
  if that heading is 179° and the camera sees -179°, the filter is corrected by -358° and gets a
  large false angular velocity. The gate before it compares normalised angles and lets this pass.
  The count is also wrong when a robot turns past ±180° but not past ±90° between two frames
  (170° to -80°).
- What Rust does: `HeadingFilter::correct` applies the shortest rotation from the filter's own
  heading to the measurement and keeps no count.
- Test: `base::numeric::kalman::tests::heading_takes_the_short_way_from_the_first_measurement`
- Parity: mask heading and angular velocity for a second after a tracker is created near ±180°

### Covariance after a ball collision
- Kind: design
- TyrSharp: `Vision/Filter/Filter2D.cs:89`, called from `Vision/Tracking/BallTracker.cs:134`
- What C# does: `ResetCovariance(c)` sets the position variance to `c` and the velocity variance to
  `c²`, while the constructor sets both to `c`. A squared variance has no meaning, but the values
  it gives do: with `c` = 1000 the velocity is uncertain by 1000 mm/s after a bounce, and it would
  be 32 mm/s without the square, less than any bounce changes it.
- What Rust does: the constructor and `reset_covariance` take both variances, and the caller names
  them. Vision has to pass 1e3 and 1e6 for the same behaviour.
- Test: `base::numeric::kalman::tests::reset_covariance_trusts_the_next_measurements`
- Parity: none when those values are passed

### Heading prediction has a horizon
- Kind: design
- TyrSharp: `Vision/Filter/Filter1D.cs:89` and `Vision/Filter/Filter2D.cs:118`
- What C# does: a position asked for more than one second from the last frame is the last position,
  but a heading is extrapolated without limit.
- What Rust does: the same limit for both.
- Test: `base::numeric::kalman::tests::time_never_runs_backwards_or_far_ahead`
- Parity: headings more than one second after the last frame

### Late frame at the start of a camera's history
- Kind: bug
- TyrSharp: `Common/Time/DeltaTimeEstimator.cs:66`
- What C# does: subtracts frame numbers as `uint`. When a frame older than the first one arrives
  (the camera tolerates being out of order by ten), its relative number is about 4.29e9. That one
  sample decides the slope, and the frame time reads as nearly zero until it leaves the history,
  after about 120 frames. The vision quality of every robot on the camera goes with it.
- What Rust does: the difference is signed, which also handles a wrapping counter.
- Test: `base::numeric::frame_time::tests::a_late_frame_at_the_start_is_harmless`
- Parity: none in practice

### Frame times stop updating when no frame number is a multiple of ten
- Kind: bug
- TyrSharp: `Common/Time/DeltaTimeEstimator.cs:63`
- What C# does: once the history is full it takes only frames whose number is divisible by ten. A
  camera that never sends such a number (odd numbers only, or a counter that several cameras share
  in turn) keeps its first hundred samples for ever, and the frame time never changes again.
- What Rust does: takes every tenth frame received, whatever its number.
- Test: `base::numeric::frame_time::tests::keeps_up_with_a_camera_that_never_sends_a_multiple_of_ten`
- Parity: different frames are sampled, so frame times differ by the jitter of the capture times

### Unusable measurements
- Kind: design
- TyrSharp: `Vision/Filter/Filter2D.cs:77`, `Vision/Filter/Filter1D.cs:71`
- What C# does: applies whatever it is given. One NaN stays in the state for good.
- What Rust does: `correct` skips a measurement that is not finite, or whose variance is not positive
  and finite. It also stops rounding from making the velocity variance negative.
- Test: `base::numeric::kalman::tests::unusable_measurements_are_skipped`,
  `variances_stay_positive_when_the_time_step_varies_wildly`
- Parity: none for finite input

### Angle median lets an opposite outlier through
- Kind: bug
- TyrSharp: `Soccer/Knowledge/OpenAngle.cs:233`
- What C# does: orders the angles by their turn from the newest one. If the newest is an outlier on
  the far side, the circle is cut through the real cluster, half of it lands at each end, and the
  outlier is the median: the one thing a median is there to prevent.
- What Rust does: `numeric::median::median_angle` orders them by their turn from the mean direction.
  Of an even number of angles both take the upper, counterclockwise, one of the two middle ones.
- Test: `base::numeric::median::tests::one_opposite_outlier_changes_nothing`
- Parity: none in practice

### Least squares without a unique solution
- Kind: design
- TyrSharp: the `QR().Solve` calls in `Vision/Estimators` and `Vision/Util/KickValidator.DirectionBacktrack.cs:97`
- What C# does: relies on an exception, and does not look at the numbers that come back.
- What Rust does: `LeastSquares::solve` returns `None` when the rows do not determine every unknown,
  or the result is not finite.
- Test: `base::numeric::lsq::tests::refuses_what_the_rows_do_not_determine`
- Parity: none for solvable systems

### Random numbers
- Kind: design
- TyrSharp: `Soccer/Navigation/Planner/Planner.cs:18`
- What C# does: draws from an unseeded `System.Random`, so no run can be repeated.
- What Rust does: `base::rng::Rng`, xoshiro256++ with an explicit seed and a stream per job.
- Test: `base::rng::tests::matches_the_reference_xoshiro256plusplus`
- Parity: TyrSharp needs a copy of this generator, with the same draws in the same order

## Open

Not a difference: Rust does what C# does, and somebody has to decide whether it should.

### Process noise is per call, not per second
- TyrSharp: `Vision/Filter/Filter2D.cs:168`, `Vision/Filter/Filter1D.cs:121`; Rust:
  `numeric::kalman::PosVelFilter::predict`
- What both do: every prediction adds the same position variance `e` and a velocity variance of
  `3e / dt²`, whatever `dt` is.
- Tuning depends on the frame rate. The velocity noise added per second goes with `1 / dt³`, so a
  100 Hz camera gets 4.6 times as much as a 60 Hz one with the same settings.
- A short step makes the velocity jump. After 300 steady steps, one more prediction followed by a
  measurement that is 3 mm off gives:

  | `dt` of that prediction | velocity afterwards |
  |---|---|
  | 10 ms | 28.7 mm/s |
  | 1 ms | 37 mm/s |
  | 100 µs | 182 mm/s |
  | 10 µs | 1633 mm/s |

  This is harmless while every camera has its own filter, and not if two cameras ever feed one.
- Options: a constant noise density, `q·[dt³/3, dt²/2, dt]` with `q = 3e / dt_nominal³`, which changes
  parity; or a lower limit on `dt` in the noise term.
- To be decided by the vision port and the owner. Until then the C# model stays, because vision parity
  is measured against it.
