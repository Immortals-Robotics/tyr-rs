# Real-time threads

What the threads that robots wait for still do that takes an unknown time. The rule is in
`crates/tyr/src/live.rs`: they do not allocate after the start, never print, and wait for no lock that
another thread can hold for long.

## Known allocations

`a_tick_does_not_allocate` (`crates/tyr/src/live/team.rs`) and `crates/tyr/tests/no_alloc.rs` check the
tick itself. These are outside of it, or not worth fixing yet:

- **Perception, every packet.** `prost` allocates the repeated fields of a vision or referee packet when
  it decodes one. `decoding_a_packet_allocates_little` in `crates/io/tests/packets.rs` keeps it small.
- **A robot's sending thread, when it connects.** `io::zmq::Push` makes new buffers for each connection.
  Opening it also blocks for up to 300 ms, which is why every robot has a thread of its own.
- **Any tick that panics.** The message and its place. Repeated panics set the emergency stop. The
  module's state is made afresh in the memory it has, as it is when the teams change ends.
- **A receive thread, when the network interfaces change.** It copies the new list and names what it
  joined in the log. It also opens its socket again after an error.
- **The housekeeping thread** has the same priority, but it is not one that robots wait for tick by tick:
  it allocates, writes files and lists the network interfaces. It sleeps between its turns, and the others
  halt the robots when a turn takes longer than `safety.housekeeping_timeout`. Recording the switched
  debug sites is not among it: that copies 20 kB into a slot that is there already, and when none is free
  the next turn tries again.

## The network

- The datagrams for the radio base station leave through the interface that the system picks for
  multicast. `io::udp::set_multicast_interface` can choose one, but the configuration has no value for it.
  On a machine with several networks, check that the route to the group is the right one.
