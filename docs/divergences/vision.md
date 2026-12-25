# vision

All TyrSharp paths are at commit 568d84c. "Rust with the C# rule" means that a figure comes
from this code with the C# rule put back, not from running TyrSharp. The figures are from
simulated detections: no league recording could be reached from where the port was written.

Contents: [the tick, cameras and time](#the-tick-cameras-and-time), [robots](#robots),
[ball trackers and the merged ball](#ball-trackers-and-the-merged-ball),
[collision with robots](#collision-with-robots), [kick detection](#kick-detection),
[flat kicks](#flat-kicks), [chip kicks](#chip-kicks), [following a kick](#following-a-kick),
[open](#open).

## The tick, cameras and time

### One tick per packet
- Kind: design
- TyrSharp: `Vision/Runner.cs:65`, `Vision/Vision.cs:47`
- What C# does: ticks on its own clock, takes every frame that has arrived since, and publishes
  once. How many frames a tick holds, and so what the kick detectors and estimators see,
  depends on the tick rate and on scheduling.
- What Rust does: `vision::tick` takes one camera frame or one geometry packet and publishes
  after each, as the architecture decided. The same packets always give the same frames.
- Test: `vision::world::the_same_packets_give_the_same_world`
- Parity: compare the frame after the last packet of each C# tick

### Every camera computer has its own clock
- Kind: bug
- TyrSharp: `Vision/Camera.cs:87`, `Vision/Vision.cs:68` and `:89`
- What C# does: takes `t_capture` as it is sent and compares it between cameras: the newest
  one is the time of the frame, and a camera more than a second behind is dropped. Cameras on
  two computers whose clocks differ by a second lose one of them for good, and by less than
  that every robot is extrapolated by the difference. A fix for one silent camera
  (TyrSharp PR 50) left this in, as noted there.
- What Rust does: estimates per camera the offset between its clock and ours from the fastest
  packets (`vision::clock`), and puts capture times on our clock. A camera is silent when no
  packet of it has arrived for `camera_timeout`, measured against the newest arrival.
- Test: `vision::world::the_clocks_of_the_camera_computers_do_not_matter`,
  `vision::world::a_camera_that_falls_silent_is_forgotten_and_the_rest_carries_on`,
  `vision::clock::tests::*`
- Parity: Rust times are on the stack clock. Compare on one machine, where the two differ by a
  constant below a millisecond, and mask times.

### A capture time is when the vision software got the image
- Kind: bug
- TyrSharp: `Vision/Camera.cs:87`; `Common/Time/DeltaTimeEstimator.cs` has the regression that
  could have corrected it, used only to show the frame rate
- What C# does: takes `t_capture` as the moment the image was taken. In the league logs of
  RoboCup 2023 and 2026 most stamps are within half a millisecond of a fixed beat (73 Hz), and
  several times a second one is about 9 ms late and the next few less so, while the vision
  computer catches up. The balls in those frames are where the beat says, not where the stamp
  says: a ball at 4 m/s is 36 mm off. Every velocity over such a frame is wrong, and a chip
  seen by one camera, whose height is in a few centimetres of image, fits to 10 mm instead of
  1 mm with a height that swings by half.
- What Rust does: puts the capture times of a camera with a fixed rate back on its beat
  (`vision::clock::Beat`): no later than any recent stamp plus the periods since. The period
  comes from the promptest stamps of two seconds. A camera whose stamps do not lie on a line
  keeps them, and `clock.regular_frames` turns it off.
- Limits, all in states that the three league logs show rarely or not at all:
  - A stamp a whole period late looks like an image left out, which is far the more common
    (one beat in five to eight has no frame; a stamp is that late 14 to 62 times a camera
    and match). That frame is given out a period late, and the frame that shows the mistake
    is left out, as it is on the beat already given out: a stall of several periods costs a
    frame for each of them. The mistake shows within 16 frames or not at all: software
    that stays a period behind for longer loses the beat, and the times are as sent until
    it is found again, two seconds later.
  - A sender's clock set back by less than the time between two frames looks like such a
    stamp. It takes out an image that was left out in the 16 frames before it, and up to 15
    frames come out most of a period early before the beat is lost.
  - A camera that changes to two thirds, three quarters or two fifths of its rate without a
    pause keeps the old beat, which half of its frames are still on, and the other frames
    come out up to half an old period early. Any other change loses the beat, with up to
    128 frames less than a period early at a slower rate, and finds the new one.
  - A source without a fixed rate whose gaps vary by less than a millisecond passes for a
    camera with a beat, and its times are moved by 0.2 to 0.5 ms on average (3 ms at worst
    in a trial with random gaps): turn `clock.regular_frames` off for a simulator that steps by
    the wall clock.
  - Without a beat (the first two seconds, or lost) the times are as sent, also when the
    software stamps the images that waited during a stall microseconds apart.
- Test: `vision::clock::tests::late_frames_are_put_back_on_the_beat`,
  `an_image_left_out_is_not_a_late_frame`, `a_stamp_a_period_late_is_not_an_image_left_out`,
  `images_stamped_all_at_once_are_not_images_left_out`,
  `a_busy_spell_does_not_take_out_an_image_that_was_left_out`,
  `a_clock_set_back_a_little_takes_no_beat_out`, `a_camera_without_a_beat_keeps_its_times`,
  `a_new_rate_is_followed`, `a_beat_found_again_is_right_from_its_first_frame`,
  `a_beat_lost_in_a_long_lag_is_found_again`, `a_beat_is_found_among_stamps_a_period_late`,
  `a_silence_starts_the_beat_anew`, `a_sender_clock_set_back_starts_the_beat_anew`,
  `the_count_of_beats_wraps`, `the_count_wraps_at_a_stamp_just_under_a_period_late`;
  `vision::camera::tests::a_late_capture_time_goes_back_on_the_beat_unless_told_not_to` and
  `a_frame_on_the_beat_of_the_one_before_is_left_out`; on a
  chip of a real match, `vision::clips::a_chip_seen_by_one_camera_has_its_height` and
  `either_camera_alone_sees_the_same_chip`
- Parity: on a recording, frames stamped late differ in time by up to a period (14 ms), and
  the frames left out after a stamp a period late are not in the output; compare with
  `clock.regular_frames` off

### A late packet is run as the newest frame
- Kind: bug
- TyrSharp: `Vision/Camera.cs:75`
- What C# does: a frame number other than the next one is logged, and the frame is processed
  whatever it is. One that was overtaken on the network moves the camera's time back, so every
  tracker is corrected with a detection from before its state, and the frame after it looks
  like a jump forward.
- What Rust does: drops a frame whose number is up to 10 behind, like a repeated one. Further
  behind means the camera computer has started again, and the camera starts from nothing, as
  in C#. A frame whose capture time is not after the one before is dropped too. After a
  packet that is dropped the same ball and robots are published again.
- Test: `vision::camera::tests::frames_are_taken_once_and_in_order`,
  `vision::camera::tests::a_time_that_does_not_advance_is_not_a_frame`,
  `vision::world::repeated_and_late_packets_change_nothing`
- Parity: none unless packets arrive out of order

### Frames lost on the network are not a restart
- Kind: bug
- TyrSharp: `Vision/Camera.cs:80`
- What C# does: resets the camera when the frame number is more than 10 away from the expected
  one in either direction. A hole of a sixth of a second in the network throws away every
  tracker of that camera, and the ball and the robots only it sees are gone until new trackers
  have grown up.
- What Rust does: only a number that goes back is a restart. After a jump forward the trackers
  carry on, and the frames that never came count as frames without a detection.
- Test: `vision::camera::tests::frames_that_never_came_count_against_a_robot`,
  `vision::camera::tests::a_camera_that_starts_again_starts_from_nothing`
- Parity: none unless packets are lost

### The ball model in force is published, not written into the config
- Kind: design
- TyrSharp: `Vision/Data/BallParameters.cs:48` and `:61`, `Vision/Runner.cs:52`
- What C# does: overwrites its own config values with what the vision geometry says about the
  ball, with change notification switched off so that they are not saved.
- What Rust does: the config stays what the user set. `BallModelCfg::model` combines it with
  the geometry's values every tick and publishes the result in `WorldFrame::ball_model`.
  `k_switch` becomes the inertia factor the trajectory model uses (see base-ball.md). What
  vision says is taken only when the result describes a ball (`base::ball::usable`): unset
  fields read as a deceleration of zero, which C# would predict with.
- Test: `vision::world::the_ball_model_comes_from_the_config_or_from_vision`
- Parity: none with `use_vision` off

### A region of interest in place of an ignored half
- Kind: design
- TyrSharp: `Vision/Vision.cs:17`, `Vision/DetectionFrameFilter.cs:7`; the C++ Tyr could switch
  off single cameras instead (`source/vision/raw/communication.cpp:16`)
- What C# does: ignores the detections with x above or below zero. What is already tracked
  there stays until its tracker has seen nothing for long enough, two seconds for a robot.
- What Rust does: `vision.roi` is a rectangle in the field, on or off. Detections outside it
  are ignored, and a tracker further outside than the radius of a robot is dropped at once.
  Within that margin it lives on as one out of sight does, so that what stands on the edge does
  not come and go with the noise. The ball is where the camera sees it on the ground, so one
  that flies can be outside before it is above the edge. A ball that left is published
  where it was last seen, as any lost ball. The clocks and calibrations of the cameras do not
  depend on the region.
- There is no switch for a single camera. One that looks elsewhere is shut out by the region;
  one that sends nonsense about the region has to be switched off at the vision software.
- Test: `vision::camera::tests::what_is_outside_the_region_of_interest_is_not_seen`,
  `vision::camera::tests::what_was_tracked_outside_a_new_region_of_interest_is_dropped_at_once`,
  `vision::world::a_shared_field_shows_only_the_half_in_the_region_of_interest`

## Robots

### A new tracker is sure that the robot stands still
- Kind: bug
- TyrSharp: `Vision/Filter/Filter2D.cs:38`, used by `Vision/Tracking/RobotTracker.cs:64` and
  `Vision/Tracking/BallTracker.cs:49`
- What C# does: gives a new filter the same number as variance of position and of velocity:
  100 for a robot, 1000 for a ball. As a velocity that is 10 mm/s and 32 mm/s of doubt about
  a start value of zero. A robot that drives at 2 m/s into view is reported at a third of
  that after five frames, a ball at a tenth, and both take about 200 ms to be right.
- What Rust does: `initial_velocity_variance`, 1e6 mm²/s² for a robot and 4e6 for a ball, when
  the velocity is not known. A tracker started from the merged robot or ball keeps the small
  variance, because its start value is good.
- Test: `vision::robot::tests::a_new_tracker_finds_the_speed_within_a_few_frames`,
  `vision::ball::tests::a_new_tracker_finds_the_speed_within_a_few_frames`
- Parity: mask velocities, and the positions merged with them, for 200 ms after a robot or
  ball comes into a camera's view

### A camera that has fallen behind counts for less
- Kind: design
- TyrSharp: `Vision/Tracking/RobotMerger.cs:105`, `Vision/Tracking/BallMerger.cs:136`
- What C# does: weights a tracker by its uncertainty at its own last frame, however long ago
  that was. A camera that has stopped sending keeps its full say for the second until it is
  dropped, with a position extrapolated over that second.
- What Rust does: adds to the position's standard deviation what the velocity's makes of the
  time the position is carried forward. Between cameras that are a frame apart this changes
  little.
- Test: `vision::robot::tests::a_tracker_that_has_fallen_behind_counts_for_less`,
  `vision::ball::tests::a_camera_that_has_fallen_behind_counts_for_less`
- Parity: merged positions in the overlap of two cameras differ by fractions of a millimetre

### Quality is the share of the camera's frames
- Kind: design
- TyrSharp: `Vision/Tracking/RobotTracker.cs:100`
- What C# does: counts the detections of the last second and multiplies by the camera's mean
  frame time, which is itself an estimate over ten seconds.
- What Rust does: one bit per frame of the camera for the last 64 frames, moved on by the frame
  numbers so that lost frames count as frames without the robot. The merged robot has the best
  quality of its cameras, as in C#.
- Test: `vision::robot::tests::quality_is_the_share_of_frames_with_the_robot`
- Parity: mask quality

### A robot beyond the walls gets no tracker
- Kind: design
- TyrSharp: `Vision/Camera.cs:191` with `:126`
- What C# does: starts a tracker for any detection and removes it in the next frame when it is
  outside the field with its boundary, so a robot held beside the field flickers.
- What Rust does: ignores such a detection.
- Test: `vision::camera::tests::a_robot_is_not_seen_inside_another_or_beyond_the_walls`
- Parity: none on the field

### A tracker for a known robot starts where the others had it
- Kind: bug
- TyrSharp: `Vision/Tracking/RobotTracker.cs:80` and `:84`
- What C# does: when another camera already tracks the robot, a new tracker starts at the
  merged position and heading of the tick before, not at the detection that started it. That
  is off by what the robot moved since, 30 mm at 3 m/s, and by what the two cameras disagree.
- What Rust does: takes velocity and turn rate from the known robot, and position and heading
  from the detection.
- Test: `vision::robot::tests::a_tracker_from_a_known_robot_starts_with_its_velocity`,
  `vision::camera::tests::a_robot_another_camera_knows_brings_its_velocity`
- Parity: a robot's first frames in a second camera

## Ball trackers and the merged ball

### A ball out of play loses its tracker every second
- Kind: bug
- TyrSharp: `Vision/Camera.cs:220` with `Vision/Tracking/BallTracker.cs:112` and `Vision/Camera.cs:205`
- What C# does: a tracker is dropped when it has had no detection inside the field lines for a
  second, while a new one may start anywhere inside the walls. A ball that lies between line
  and wall, where it is before every ball placement, loses its tracker once a second and is
  gone for the three frames the next one needs to grow up.
- What Rust does: both rules use the walls.
- Test: `vision::world::a_ball_out_of_play_stays_in_sight`
- Parity: mask the ball while it lies outside the lines

### A tracker takes the first detection in reach, not the nearest
- Kind: bug
- TyrSharp: `Vision/Camera.cs:220`
- What C# does: offers each detection to the trackers in turn, and the first that can reach it
  takes it. Reach is 15 m/s times the time since the tracker's last detection, 150 mm after one
  frame, so a reflection or a second ball near the real one is taken by the ball's tracker
  when it comes first in the packet.
- What Rust does: `ball::assign` pairs trackers and detections by distance, nearest pair first.
- Test: `vision::ball::tests::each_tracker_takes_its_nearest_detection`
- Parity: mask the ball while two detections are within 150 mm of one tracker

### One tracker more than the limit
- Kind: bug
- TyrSharp: `Vision/Camera.cs:227`
- What C# does: refuses a new tracker when there are more than `MaxBallTrackers`, so a camera
  holds 11.
- What Rust does: holds 10, the capacity of the list.
- Test: `vision::ball::tests::a_detection_out_of_reach_starts_a_tracker_where_one_may`
- Parity: none in practice

### Every new tracker moves like the ball
- Kind: bug
- TyrSharp: `Vision/Camera.cs:237` with `Vision/Tracking/BallTracker.cs:61`
- What C# does: starts every new tracker with the velocity of the published ball, wherever the
  detection is. The other branch, with a limit of 500 mm on the tracker's reach, is never
  taken, because the published ball is never null. A false detection far from a fast ball
  starts at the ball's speed and, sure of it (see the entry on the initial variance), is slow
  to lose it.
- What Rust does: a new tracker within `min_search_radius` of the published ball takes its
  velocity; any other starts at rest and unsure. The 500 mm limit is dropped. A ball that no
  camera sees is published at rest, which is no knowledge of how it moves: a tracker that
  starts near it is unsure too.
- Test: `vision::camera::tests::a_ball_coming_into_view_is_followed_at_once_and_another_ball_is_not_given_its_speed`,
  `vision::camera::tests::a_lost_ball_says_nothing_about_how_a_new_one_moves`,
  `vision::world::a_ball_that_comes_back_is_not_taken_to_be_at_rest`
- Parity: none for the ball itself

### A frame without the ball hands it to something else
- Kind: bug
- TyrSharp: `Vision/Tracking/BallMerger.cs:58`
- What C# does: of the trackers of one camera that are where the ball can be, takes the one
  with the newest detection, and the first in the list when they are level. When a frame
  misses the ball and shows something else within reach (300 mm at least), that is the ball
  for a frame, and for good if its tracker is the older one.
- What Rust does: takes the nearest to where the ball was. A tracker counts as
  `unseen_penalty` (3 m/s) further away for the time since its last detection, so that one
  the ball has left behind does not stay the nearest until it dies.
- Test: `vision::ball::tests::a_frame_without_the_ball_does_not_hand_it_to_something_else`,
  `vision::ball::tests::the_ball_is_looked_for_where_it_can_be`,
  `vision::world::detections_that_drop_out_change_little`
- Parity: mask the ball while a second tracker is within its search radius

### The detection of a frame is handed on once, by that frame
- Kind: design
- TyrSharp: `Vision/Tracking/BallMerger.cs:96` and `:132`
- What C# does: the merger clears each tracker's `Updated` flag and passes on one detection per
  tick, the last in camera order. When two cameras saw the ball in one tick the estimators get
  one of the two detections, and a tracker that the merger did not select keeps its flag and
  hands in an old detection later.
- What Rust does: the tracker's flag is cleared when its camera predicts, and the merged ball
  carries the detection of the camera whose frame is being processed, if that frame had one.
- Test: `vision::ball::tests::cameras_are_merged_by_certainty`
- Parity: the estimators see every detection in Rust; mask fits by their record count

### A ball lost in the air stays in the air
- Kind: bug
- TyrSharp: `Vision/Vision.cs:130`
- What C# does: a ball without a tracker keeps its last position with zero velocity, height
  included. A chip whose trackers die before it lands hangs there until the ball is found
  again, and the merger looks for it where each camera would see a ball at that height.
- What Rust does: puts it on the ground below where it was. While a tracker still lives, a
  ball out of sight follows the fit in both, and comes down with it.
- Test: `vision::world::a_ball_lost_in_the_air_is_put_on_the_ground`
- Parity: mask the height of a lost ball

## Collision with robots

### A ball leaving a robot is turned back into it
- Kind: bug
- TyrSharp: `Vision/Data/RobotCollisionShape.cs:47` (path traced back), `:83` (hull entry)
- What C# does: traces the ball back along its velocity and bounces it off the edge it finds,
  however far back that is. A ball inside a robot always has such an edge behind it, so the
  "already moving away" results without a velocity can never be returned. A ball that has just
  bounced, or was just kicked, and whose filtered position is still inside is taken for one that
  came in through the opposite side: at (30, 0) in a robot facing +x, moving at +3250 mm/s, it
  is given -1300 mm/s.
- What Rust does: compares the way back to the entry with the way ahead to the exit. When the
  exit is nearer the ball is on its way out: a `Hit` without a velocity.
- Test: `vision::collision::tests::a_ball_on_its_way_out_is_left_alone`,
  `random_bounces_lead_out_and_never_speed_up`
- Parity: mask ball trackers whose position is inside a robot

### A slow ball inside a robot
- Kind: bug
- TyrSharp: `Vision/Data/RobotCollisionShape.cs:33`
- What C# does: when the ball is slower than 10 mm/s over the field it invents a velocity, the
  vector in mm from the nearest edge of the hull to the ball, read as mm/s. The test ignores the
  robot's motion, so the invented velocity is added to that of a robot running into a resting
  ball, while a ball carried along by a moving robot has no relative velocity and no direction,
  the case the branch exists for, and gets no collision at all.
- What Rust does: tests the speed relative to the robot. Below 10 mm/s there is nothing to
  bounce: a `Hit` on the nearest side without a velocity. The caller still resets the covariance.
- Test: `vision::collision::tests::a_ball_that_moves_along_with_the_robot`, `a_moving_robot`
- Parity: mask ball trackers whose position is inside a robot

## Kick detection

### Kick detection looks at one camera at a time
- Kind: design
- TyrSharp: `Vision/Util/SlowKickDetector.cs:34`, `Vision/Util/FastKickDetector.cs:35`,
  `Vision/Util/KickValidator.cs:37`
- What C# does: ticks at 100 Hz. The slow detector keeps the last 5 merged frames with a new
  detection of any camera and groups them by camera in the validators; the fast one keeps 3 per
  camera. How much the slow window holds depends on the tick rate and on how many cameras see the
  ball: with two cameras a group has 2 or 3 samples. The velocity validator also adds up its
  samples over the groups (`KickValidator.Velocity.cs:14`), so one good pair in each of two cameras
  passes.
- What Rust does: each camera has a history of its last 5 detections, both detectors read it, and
  there is one group. The rule that a gap of 100 ms clears the history, in C# the fast detector's
  only, applies to both, as does a capture time that does not advance (so no time difference is
  zero).
- Test: `vision::kick::detect::tests::a_history_starts_over_after_a_gap`,
  `vision::kick::detect::tests::a_fast_kick_brings_the_detections_of_all_cameras`
- Parity: mask which frame a kick is found in

### Kicks are looked for in the detections, not in the merged ball
- Kind: design
- TyrSharp: `Vision/Util/KickValidator.Distance.cs:36`, `Vision/Util/KickValidator.InKicker.cs:28`,
  `Vision/Util/SlowKickDetector.cs:95`, `Vision/Util/FastKickDetector.cs:69`
- What C# does: the distance validator, and the position and time of a kick that is not traced
  back, use the merged ball; the in-kicker validator uses the mean of the newest detections of all
  cameras. The merged ball lags behind a kick, by 11 to 135 mm in the first 40 ms in a simulation
  of one tracker with the C# noise settings (the low end when the robot collision resets the
  covariance until the kick). It then leaves the robot's 130 mm one or more frames late. Cameras
  that have not seen the kick hold both means back further.
- What Rust does: uses the camera's own detection and its capture time everywhere.
- Test: `vision::kick::detect::tests::a_lagging_merged_ball_does_not_delay_a_kick`
- Parity: mask the position and time of kicks, and the frame they are found in

### Kick traced back to the kicker only by chance
- Kind: bug
- TyrSharp: `Vision/Util/KickValidator.DirectionBacktrack.cs:24` and `:55`,
  `Vision/Util/KickValidator.cs:11`
- What C# does: accepts a direction when an angle in degrees is below `Math.PI`, and takes that
  angle with `AngleWith`, which is the direction of the difference between the two unit vectors and
  not the angle between them. For a kick that is slightly off the robot's facing this is about 90°
  away from the facing, so whether it passes depends on where on the field the robot looks. Most
  kicks keep the position and time of the first frame, which can be before or after the kick.
  `MaxAngleDiff` (45°) is not used.
- What Rust does: traces back every kick within `max_angle_diff` of the facing.
- Test: `vision::kick::detect::tests::a_kick_is_traced_back_to_the_kicker`
- Parity: mask the position and time of slow kicks

### Kick time fitted through a ball that has not been kicked yet
- Kind: bug
- TyrSharp: `Vision/Util/KickValidator.DirectionBacktrack.cs:86`
- What C# does: fits time against distance from the kick position to all five samples. The first
  one is the last at the robot, and often the ball still lies at the kicker in it, so the line is
  bent towards an earlier kick. It also takes the distance without a sign, which is wrong for a
  ball that is seen behind the kick position.
- What Rust does: fits the path and the time to the four later samples, and measures the distance
  along the path. In 3000 simulated kicks at 5 to 6 m/s the largest time error falls from 5.9 to
  1.1 ms (35 to 6 mm of flight). For kicks below 1.7 m/s, where noise dominates, the largest error
  grows from 38 to 52 ms, because there is one sample less.
- Test: `vision::kick::detect::tests::a_kick_is_traced_back_to_the_kicker`
- Parity: mask the time of slow kicks

### Ball rolling past a front corner taken for a kick
- Kind: bug
- TyrSharp: `Vision/Util/KickValidator.cs:16`
- What C# does: checks the distances and that the ball is in a cone in front of the robot, but not
  that its path starts at the kicker. A ball that rolls past a front corner without touching it
  crosses the 170 mm distance inside the cone and counts as kicked by that robot.
- What Rust does: also requires that the path crosses the line in front of the kicker inside the
  same cone, so within 75 mm of its middle. Of 20000 simulated balls that pass 112 to 160 mm from
  a robot's centre, 3.5% are still taken for a kick, against 13.8% without this check.
- Test: `vision::kick::detect::tests::a_ball_that_rolls_past_a_robot_is_not_kicked`
- Parity: mask slow kicks whose path misses the kicker

### Fast kick given to the robot it was kicked at
- Kind: bug
- TyrSharp: `Vision/Util/FastKickDetector.cs:62` and `:83`
- What C# does: checks that some robot is within 150 mm of the ball in the first of the three
  frames, then names the robot closest to the ball in the second frame as the kicker, whichever it
  is. At 6 m/s the ball is up to 100 mm away by then and can be closer to an opponent beside its
  path. The distances are to the robots of the third frame.
- What Rust does: the kicker is the closest robot within 150 mm of the ball in the first frame,
  with the robots of that frame.
- Test: `vision::kick::detect::tests::a_fast_kick_belongs_to_the_robot_the_ball_was_at`
- Parity: mask the kicker of fast kicks with two robots near

### One slow kick reported twice
- Kind: bug
- TyrSharp: `Vision/Util/SlowKickDetector.cs:85`
- What C# does: compares the time of the first frame in the window with the time of the last kick,
  which can be traced back. At just over 600 mm/s the ball takes up to 108 ms from the kicker to
  the 170 mm distance, more than the minimum of 100 ms, so another camera can report the same kick.
- What Rust does: compares the times of the two kicks.
- Test: `vision::kick::detect::tests::a_slow_kick_that_two_cameras_see_is_one`
- Parity: none in practice

### Which robot kicked no longer depends on dictionary order
- Kind: design
- TyrSharp: `Vision/Util/SlowKickDetector.cs:76`
- What C# does: takes the first robot in dictionary order that validates.
- What Rust does: yellow first, then by id. Two robots validate only when they squeeze the ball out
  sideways between them. The 1000 mm limit from robot to ball is dropped, because the ball has to
  start within 170 mm anyway.
- Test: `vision::kick::detect::tests::the_kicker_is_the_robot_that_the_ball_leaves`
- Parity: none

## Flat kicks

### A redirected ball that turns ends its own fit
- Kind: bug
- TyrSharp: `Vision/Estimators/Direct/DirectKickEstimator.cs:278`
- What C# does: compares the direction of the last 10 detections with the velocity at the moment of the kick. The spin of a redirected ball bends its path, so a kick that the redirect fit predicts correctly is dropped once it has turned by 20 degrees.
- What Rust does: compares with the way the fitted ball moves over the time of those 10 detections.
- Test: `vision::kick::flat::tests::a_redirect_that_turns_as_predicted_is_not_done`
- Parity: the end of kicks with incoming spin

### A ball that comes straight back is taken for the same kick
- Kind: bug
- TyrSharp: `Vision/Estimators/Direct/DirectKickEstimator.cs:286`
- What C# does: takes the absolute value of the dot product, so a ball that bounced back along its path has no direction error and the fit ends only when its mean error exceeds 100 mm.
- What Rust does: directions are signed. Backspin that brings the ball back is no exception to make, because the comparison is with the predicted movement.
- Test: `vision::kick::flat::tests::done_when_the_ball_bounces_off`
- Parity: the end of kicks that bounce back

### A kick that was seen for less than 100 ms never ends
- Kind: bug
- TyrSharp: `Vision/Estimators/Direct/DirectKickEstimator.cs:130`
- What C# does: does not end a kick while its detections span less than 100 ms. If the ball is lost before that, the estimator stays, however far outside the field its prediction is.
- What Rust does: the 100 ms count from the first detection to now.
- Test: `vision::kick::flat::tests::done_at_a_robot_and_outside_the_field`
- Parity: kicks that lose the ball at once

### The search for the spin of a redirect prefers what it tries last
- Kind: bug
- TyrSharp: `Vision/Estimators/Direct/RedirectKickSpinAwareFitter.cs:70`
- What C# does: at each step of the bisection it fits with a little less and a little more spin and follows the better one. Both searches are cut off at 50 evaluations, and the second continues from the result of the first, so it often looks better only because it searched longer.
- What Rust does: both searches start from the same point, and the next step starts from the better one. In the test (200 kicks, 45 detections, 1 mm of noise, known direction) the median error of the measured factor is 0.02 instead of 0.15.
- Test: `vision::kick::flat::tests::the_spin_that_is_left_is_measured`
- Parity: spin and velocity of redirect fits

### The oldest pair of the ball history is not looked at
- Kind: bug
- TyrSharp: `Vision/Estimators/Direct/DirectKickEstimator.cs:169`
- What C# does: searches the history for the arriving ball with `i > 1`, although entry 1 has a predecessor. With two entries it finds nothing.
- What Rust does: looks at every pair.
- Test: `vision::kick::flat::tests::finds_the_ball_as_it_arrived`
- Parity: none in practice

### The error of a redirect fit is halved
- Kind: design
- TyrSharp: `Vision/Estimators/Direct/DirectKickEstimator.cs:229`
- What C# does: halves the reported error of the redirect fit to prefer it over the other flat fits. The halved value then also meets the 100 mm limit (200 mm in effect) and the comparison with the chip estimator.
- What Rust does: prefers it by the same factor among the flat fits, and reports the real mean distance.
- Test: `vision::kick::flat::tests::redirects_with_incoming_spin`
- Parity: `KickFit::error` of redirect fits, and what the kick manager chooses by it

### The first search starts from the sliding fit
- Kind: design
- TyrSharp: `Vision/Estimators/Direct/DirectKickEstimator.cs:59`
- What C# does: starts the two-phase search at the detected kick position with a speed from a line through the distances to that position (`GetKickSpeed`). That speed is too low if the ball passes the position during the detections, and arbitrary if they are all from one moment. The redirect search has a third guess of its own.
- What Rust does: both start from the solution of the sliding fit. If that has no solution, the detections do not contain a speed and there is no fit.
- Test: `vision::kick::flat::tests::nothing_to_fit`
- Parity: small differences in the first fits of a kick

### A kick ends when the ball stops
- Kind: design
- TyrSharp: `Vision/Estimators/Direct/DirectKickEstimator.cs:123`
- What C# does: has no rule for a ball at rest. With real detections the noise has a random direction and ends the fit through the direction check; without noise it stays.
- What Rust does: ends the fit when the predicted ball has stopped.
- Test: `vision::kick::flat::tests::done_when_the_ball_has_stopped`
- Parity: the end of kicks that come to rest

## Chip kicks

### The kick time of a chip is searched too coarsely
- Kind: bug
- TyrSharp: `Vision/Estimators/Chip/ChipKickLinearTimeOffsetFitter.cs:41` and `:95`, `ChipKickLinearPositionTimeOffsetFitter.cs:41` and `:93`
- What C# does: the bisection over the time offset stops at steps of 1.6 ms, so the kick time
  is up to 1.5 ms off even with perfect data. It also compares the sum of absolute residuals
  of a solution that minimises squares, which is not smooth in the offset. With one camera
  the time error turns into height: on perfect data the ball is 30 mm off in the median and
  84 mm in one case of ten (Rust with the C# rule, 400 random kicks).
- What Rust does: goes on to 0.05 ms and compares squared residuals. 2 mm and 6 mm on the
  same kicks; with 6 mm of noise the median goes from 38 to 15 mm.
- Test: `vision::kick::chip::tests::recovers_an_exact_chip`, `recovers_a_noisy_chip`
- Parity: chip fits differ by up to 1.6 ms and, with one camera, about 100 mm.

### The first bounce spoils the fit of the first flight
- Kind: bug
- TyrSharp: `Vision/Estimators/Chip/ChipKickEstimator.cs:104`
- What C# does: it switches to the fit through the bounces when the newest detection is later
  than the landing of a parabola that was fitted to that detection too. A detection from after
  the bounce makes that parabola land later, or too steep to be accepted, so the switch can be
  missed for good. With one camera and perfect data about 9 % of the updates between 0.1 and
  0.4 s after the landing had no fit (Rust with the C# rule).
- What Rust does: decides with the previous fit, before the new detection is fitted, and at
  90 % of the flight, because the landing time is an estimate. The fit through the bounces is
  the same model and as good for the rest of the flight.
- Test: `vision::kick::chip::tests::an_exact_chip_survives_the_landing`, `follows_the_ball_through_the_bounces`
- Parity: solver and fit from 90 % of the first flight on.

### The kick time drifts out of the search range
- Kind: bug
- TyrSharp: `Vision/Estimators/Chip/ChipKickLinearTimeOffsetFitter.cs:71`, `ChipKickLinearPositionTimeOffsetFitter.cs:71`
- What C# does: searches 1.6 to 98 ms before the oldest record it still has. The records are
  thinned out from the front, so with several cameras the oldest one can be 200 to 350 ms after
  the kick before the ball lands, and the true kick time cannot be found any more.
- What Rust does: searches before the first record there ever was.
- Test: `vision::kick::chip::tests::a_long_flight_keeps_its_kick_time`
- Parity: long chips seen by three or more cameras.

### A camera without calibration is placed at (0, 0, 2000)
- Kind: bug
- TyrSharp: `Vision/Util/BallProjection.cs:23`
- What C# does: fits the chip to detections as if that camera hung there. The fit is
  meaningless, and a ball above 2 m projects to the wrong side.
- What Rust does: leaves out detections of cameras whose position is unknown. Without any known
  camera there is no chip fit.
- Test: `vision::kick::chip::tests::a_camera_without_a_position_is_left_out`
- Parity: runs without a geometry packet for every camera.

### A chip that is lost from sight never ends
- Kind: bug
- TyrSharp: `Vision/Estimators/Chip/ChipKickEstimator.cs:126`, `:131`, `:141` and `:173`
- What C# does: `IsDone` stays false without records, with records spanning less than 0.1 s, without a
  fit, and for a ball at rest with 25 records or fewer. If the ball is not seen again nothing
  ends the estimator, and `KickEstimators` starts no new chip estimator while there is one.
- What Rust does: the 0.1 s count from the kick to now, not over the records; without a fit it
  is over 1 s after the kick; a ball at rest is over whatever the number of records.
- Test: `vision::kick::chip::tests::done_when_the_ball_stays_out_of_sight`, `done_when_the_ball_is_somewhere_else`
- Parity: how long an estimator lives when the ball is lost.

### A chip estimator gives up after a time, not after a count
- Kind: design
- TyrSharp: `Vision/Estimators/Chip/ChipKickEstimator.cs:92` and `:136`
- What C# does: counts the failed fits of the whole kick and gives up after 12, however far
  apart they were and however many cameras deliver them: twice as fast under two cameras as
  under one.
- What Rust does: gives up when every fit has failed for `max_time_failing` (150 ms, some ten
  frames of one camera). A fit that works starts the time again.
- Test: `vision::kick::chip::tests::fits_that_keep_failing_end_the_kick_and_one_that_works_starts_the_wait_again`,
  `vision::kick::chip::tests::done_when_the_fit_is_lost`
- Parity: none while fits succeed

### A chip that does not hop is no chip
- Kind: design
- TyrSharp: `Vision/Estimators/Chip/ChipKickLinearTimeOffsetFitter.cs` (`PostProcess`)
- What C# does: accepts any upward speed from 0 and any horizontal speed from 100 mm/s.
- What Rust does: a fit whose hop is below `min_hop_height` (443 mm/s upwards) counts as a
  failed fit, for the bounce fit too: `predict` would keep that ball on the ground, and that
  is the flat estimator's job. With the 60° limit this includes the 100 mm/s limit.
- Test: `vision::kick::chip::tests::a_flat_kick_fits_worse_as_a_chip`
- Parity: chip fits to flat kicks.

### The hop of a flat kick is not a chip
- Kind: design
- TyrSharp: `Vision/Estimators/KickEstimators.cs:180`
- What C# does: believes whichever fit is closer to the detections. A hard flat kick leaves the
  ground a little too, or looks like it, and a low chip fits that better than a kick along the
  ground does: 1 against 6 mm. In one real match (Rust with the C# rule) the ball was
  published in the air some 30 times that way, mostly for 10 to 80 ms and under 60 mm up.
- What Rust does: takes a kick for a chip only when the fit rises by `kick.chip.min_height`
  (75 mm), half the height of a robot, which stops such a ball either way. Nearly every real
  chip in the logs starts above that. Four are noticed 20 to 50 ms later than without the
  limit, three of them about 90 mm high, and two hops of 55 mm that TIGERs' tracker has off
  the ground too are not published. A chip once believed is followed down whatever its height.
- Test: `vision::kick::tests::the_hop_of_a_flat_kick_is_not_a_chip`,
  `vision::kick::tests::a_low_chip_that_fits_worse_is_given_up_once_the_kick_has_settled`,
  `vision::kick::tests::a_hop_that_ends_at_a_robot_is_given_up_once_the_kick_has_settled`
- Parity: chips under 75 mm are published on the ground, with the velocity of the flat fit, or
  of the trackers once that fit has ended.

### Choosing between known and estimated kick position
- Kind: design
- TyrSharp: `Vision/Estimators/Chip/ChipKickEstimator.cs:216`
- What C# does: compares a sum of |x| + |y| errors of a parabola without bounces, needs the fit
  from the known position to exist, and checks the 60° limit after choosing.
- What Rust does: compares the mean error that the fit reports, checks both fits first, and
  takes whichever is left. Off by default, as in C#.
- Test: `vision::kick::chip::tests::finds_the_kick_position_with_two_cameras`
- Parity: only with `fit_position` on.

### Rows of the chip equations are in mm
- Kind: design
- TyrSharp: `Vision/Estimators/Chip/ChipKickLinearTimeOffsetFitter.cs:80`, `ChipKickLinearPositionTimeOffsetFitter.cs:80`
- What C# does: multiplies each equation by the height of its camera, so a higher camera counts
  for more. The equations themselves are right.
- What Rust does: divides by it: every detection counts in mm at the height of the ball.
- Test: none; the same solution when the cameras are equally high.
- Parity: small, with cameras at different heights.

## Following a kick

### A kick straight back is taken for the same kick
- Kind: bug
- TyrSharp: `Vision/Estimators/KickEstimators.cs:170`
- What C# does: compares the direction of a detected kick with the kick being followed by the
  absolute value of their dot product. A ball that is sent back along its path within 500 mm
  of where it was kicked is the same kick to it, and the old estimator goes on until its
  error ends it.
- What Rust does: compares the signed directions.
- Test: `vision::kick::tests::a_kick_back_the_way_the_ball_came_is_a_new_kick`
- Parity: redirects straight back

### A new kick keeps the old chip estimator
- Kind: bug
- TyrSharp: `Vision/Estimators/KickEstimators.cs:134`
- What C# does: starts a chip estimator only when there is none. When a detected kick differs
  enough from the one being followed to replace the flat estimator, the chip estimator of the
  old kick stays, and the new kick cannot be a chip until that one has given up.
- What Rust does: a new kick ends both. That holds when the fast detector is the first to
  find it, which starts no chip estimator: the slow detector starts one a few frames later.
- Test: `vision::kick::tests::a_kick_back_the_way_the_ball_came_is_a_new_kick`,
  `vision::kick::tests::a_kick_somewhere_else_is_a_new_kick`,
  `vision::kick::tests::a_new_kick_found_by_the_fast_detector_ends_the_old_chip_estimator`
- Parity: chips that follow another kick within about a second

### A chip over a robot is taken for a kick into it
- Kind: bug
- TyrSharp: `Vision/Estimators/KickEstimators.cs:81` with
  `Vision/Estimators/Direct/DirectKickEstimator.cs:126`
- What C# does: when the estimator it believes is done, drops all of them. Every chip is
  first taken for a flat kick, because a chip fit needs eight detections, and a flat kick is
  done when its ball reaches a robot. With a robot 300 to 600 mm in front of the ball, as at
  a free kick over a defender, that can happen before the chip is told, and the ball is then
  published on the ground for its whole flight: in about a quarter of simulated chips over a
  defender (Rust with the C# rule).
- What Rust does: until `settle_time` (0.5 s) after the kick, a flat estimator that is done
  goes alone. The chip estimator has until then to come up with a chip, and its fit must be
  better than the flat one was when it ended: what comes off a robot can always be fitted as
  some chip, but not well. Flat kicks into a robot are published as a flight no more often
  than with the C# rule (3 of 148 simulated, both ways).
- Test: `vision::world::a_chip_over_a_defender_is_a_chip`,
  `vision::world::a_ball_kicked_into_a_robot_stays_on_the_ground`
- Parity: chips over a robot near the kicker

### A kick without a fit is the same kick as any other
- Kind: bug
- TyrSharp: `Vision/Estimators/KickEstimators.cs:139` and `:142`
- What C# does: a detected kick is compared with the one being followed only when that has a
  fit. Without one, any kick is taken for the same, and the estimators go on with the
  detections of the old kick.
- What Rust does: without a fit, a kick more than `detect.slow.min_interval` (100 ms) after
  the last one is a new kick.
- Test: `vision::kick::tests::a_kick_without_a_fit_is_told_from_the_next_by_its_time`
- Parity: none in practice

### The trackers take the velocity of the fit
- Kind: design
- TyrSharp: `Vision/Vision.cs:147`
- What C# does: while a fit explains a flat kick, the ball's velocity comes from the fit and
  its position from the trackers, whose filters learn of the kick from the detections alone.
  After a 5 m/s kick the published position is up to 150 mm behind the ball, still 60 mm
  after 140 ms, and catches up after 230 ms (Rust with the C# rule), with a velocity beside
  it that is right.
- What Rust does: gives the fit's velocity to the tracker of each camera that follows the
  ball, every frame while the fit is on the ground, and merges them again for the ball of
  that frame. On the same kick the position is up to 55 mm behind in the first 30 ms, about
  20 mm after 70 ms and below 10 mm from 90 ms on (the worst of eight simulated kicks).
- Test: `vision::world::a_flat_kick_is_followed_by_the_ball_model`
- Parity: mask the ball's position for 250 ms after a kick

### A flat estimator without a fit gives up
- Kind: bug
- TyrSharp: `Vision/Estimators/Direct/DirectKickEstimator.cs:126` and `:140`,
  `Vision/Estimators/KickEstimators.cs:148`
- What C# does: an estimator that has no fit is never done, and no new one is started while it
  is there and no fit is followed.
- What Rust does: it is over one second after its first detection, at once if it has none.
- Test: `vision::kick::flat::tests::nothing_to_fit`
- Parity: none in practice

### The ball of the past is sampled by time
- Kind: design
- TyrSharp: `Vision/Estimators/KickEstimators.cs:67`
- What C# does: keeps the published ball of the last 20 ticks for the redirect fit to find the
  ball as it arrived.
- What Rust does: keeps 20 samples at least 10 ms apart, which is what 20 ticks were, however
  many packets arrive in that time.
- Test: `vision::kick::tests::the_ball_of_the_past_is_kept_at_most_every_10_ms`
- Parity: small differences in redirect fits

### A fit without error counts
- Kind: design
- TyrSharp: `Vision/Estimators/KickEstimators.cs:183`
- What C# does: ignores a fit whose mean error is exactly zero.
- What Rust does: any fit counts.
- Test: none; real detections never fit exactly
- Parity: none

## Open

Questions for whoever tunes vision on the field. None of them blocks the port.

- **Process noise per frame.** The Kalman filters add `step_variance` per call, as C# does, so
  a tracker of a 100 Hz camera is more agile than one of a 60 Hz camera. See base-numeric.md.
- **Redirect fit.** The spin of a redirected ball is found by a bisection around a
  three-parameter search. One search over velocity and spin factor together was measured
  better on simulated kicks (velocity error 8 against 22 mm/s) and is simpler. Not done,
  because the model of how spin survives a redirect is the larger unknown and needs real kicks.
- **A flat kick that looks like a chip.** With one camera a flat kick and a low chip are told
  apart late. `kick::tests::a_chip_takes_over_when_it_fits_clearly_better_and_its_bounces_are_no_kicks`
  and `kick::chip::tests::a_flat_kick_fits_worse_as_a_chip` cover the clear cases.
- **Loss of speed on a robot.** The collision keeps the C# rule (up to 60 % on the hull, all of
  it on the front). A coefficient of restitution per surface would be the physical model.
- **A ball that only passes a robot** is still taken for a kick in 3.5 % of simulated cases.
- **A camera clock set back by less than `clock.max_delay`** (100 ms) looks like slow
  packets, and the estimate follows it only at `max_drift`, 0.5 ms per second. Until then that
  camera's frames are taken to be older than they are. A minimum over a sliding window would
  follow in half a second, at the price of believing half a second of congestion. NTP slews
  steps this small, so it takes a clock set by hand.
- **Two vision computers that disagree.** A geometry packet replaces the field and the ball
  model as a whole, and adds to the camera calibrations. If two senders describe different
  fields, the field flips with every packet.
- **Counts of camera frames.** `grown_up_age`, `max_health` and the 64 frames behind
  `quality` count frames of one camera, as in C#, so a 100 Hz camera is trusted sooner than a
  60 Hz one. They are counts of data, not of ticks, and the same packets give the same result,
  but durations would be the same on every setup.
- **The first fits of a kick seen by two cameras.** Where the cameras disagree by a few
  centimetres, the first three or four fits after a fast kick mix their detections and can
  point well off the kick. For those 40 ms the trackers are given that velocity. C# has the
  same fits, without the trackers.
- **Which one is the ball at the start.** With no ball published yet, the first tracker that
  grows up is the ball, and stays it while it is seen. Confidence and motion are not looked
  at. The game controller's ball placement position would be a hint, but vision does not see
  the referee.
- **A chip fit with nothing to compare it with.** When no flat fit is followed, any chip fit
  under `chip.max_error` (100 mm) that rises by `chip.min_height` is believed, and a ball that comes off a robot, a wall or
  the goal net gives such fits. The second review counted a flight in about half of simulated
  flat shots across the goal line, as with the C# rule. While a false chip flies, new kicks
  are ignored. A limit on what a chip can be (speed, angle, where it lands) is the next step,
  and needs real kicks to set.
- **The ball across cameras.** The penalty for an unseen tracker ranks the candidates of one
  camera. A false ball that only another camera sees is taken as soon as the 15 m/s search
  radius reaches it, and once the ball has been handed over, the real one is not taken back
  while the false one is seen. Comparing the candidates of all cameras would fix the first.
- **Two kicks within 100 ms**, with no fit for the first: the second is taken for the same
  kick, and the chip estimator goes on with the old detections. It takes a pass of less than
  half a metre that is chipped on at once.

## Real matches

`cargo run --release -p vision --example gamelog -- <log.gz> a ref=1` runs vision over a league
log and compares it with the league trackers recorded in it (ER-FORCE's and TIGERs'). A log
has no ground truth, so a difference is a question, not an error. Three matches were run:
RoboCup 2023 division A (TIGERs Mannheim against ZJUNlict) and RoboCup 2026 division A
(RoboCIn against TIGERs Mannheim) and B (Warthog Robotics against TRAPS).

- No error in 1.0 million camera frames. A tick takes 6 µs on average and 0.4 ms at worst.
- Robots are 0.0 mm from TIGERs' tracker at the median and 17 mm at 99 %; the ball 0.4 to
  1 mm at the median.
- Every flight of that tracker longer than 0.2 s is a flight of ours, but one of 0.21 s in
  2023 that it puts 764 mm high, which no flight of 0.21 s is.
- It has a kick where we slide or fly in 98.6 to 100 % of the cases, and we slide or fly at
  93 to 96 % of its kicks. With the capture times as sent it was 96 % in 2023 too, with six times
  as many of ours that it has no kick at: a late frame looks like a ball that speeds up.
  Three of the 24 kicks of 2023 that we have only with the times as sent were looked at
  frame by frame (467.4 s, 2121.4 s, 3426.0 s): in each the detections move on at an even
  12 to 14 mm a frame, and the tracker's kick, like ours without the beat, starts at a frame
  stamped late.
- The cameras send 57 to 65 frames a second on a beat of 70 to 73 Hz: one beat in five to
  eight has no frame. Capture times are on a beat in 99.7 to 99.8 % of the frames (it is
  lost 1 to 4 times a camera and match), and after it by more than 1 ms in 4 to 6 % of them.
  The worst are at the latest that this measure can show, 15/16 of a period (12.8 ms in
  2026, 13.4 ms in 2023): some stamps are later than that, and are taken for an image left
  out until the frames after them show otherwise, 14 to 62 times a camera and match.

What they leave open:

- **Flights shorter than 0.1 s.** 2 in the 2026 division A match and 7 in 2023. Two or three
  are pieces of a real chip whose fit fails for a frame. In the others the first fits, to
  eight or nine detections, are of a chip of 100 to 200 mm, and the next detections take it
  back. Waiting for those would show every real chip 20 to 30 ms later. One such fit is enough:
  with 1 mm of noise 46 of 200 simulated hops of 40 mm are still taken for a chip, and mostly
  stay one (all 200 without the limit).
- **The height of a chip in one camera** is a tenth to a fifth short of what two cameras
  give, and the ball lands 50 ms early (`clips::either_camera_alone_sees_the_same_chip`). The
  published ball is within 6 mm of its image in that camera, so it is what the camera's
  calibrated position is good for, or a model of the image that misses something.
- **After the first bounce** the published ball is up to 140 mm from its image. How much a
  bounce keeps is a config value that no log was fitted to.
- **Jumps.** The ball is published more than 150 mm from where it was going 5, 25 and 76 times
  a match, by 0.8 m at worst. Most are where a kick fit takes over from the trackers. Not
  looked at one by one.
- **Another ball than the tracker's.** In 2023 the ball on the ground is more than 300 mm
  from that of TIGERs' tracker in 1.0 % of the samples. The seven longest spells, 88 % of
  them, are in the penalty shootout, under HALT, with two real balls on the field that cameras
  see at the same time. Nothing in the images says which one counts.
- **Slides the tracker has no kick at.** 5 of 390 in 2023 and 2 of 141 in division B, where
  it was 2 and 0 before a frame was left out after a stamp a period late. Likely the frame
  before that one, which is given out a period late and looks like a ball that stops and
  starts. Not looked at.
- **A ball hidden at a dribbler** is lost after a moment, as in TIGERs' tracker. ER-FORCE's
  keeps it at the robot, which is what the AI wants to know.
- **No recording of our own cameras**, and no numeric run against C#.
