--------------------------- MODULE Safepoint ---------------------------
(***************************************************************************)
(* The safepoint protocol between the collector and mutator threads        *)
(* (docs/architecture.md, sections 4 and 7.3).                             *)
(*                                                                         *)
(* A collection is requested (by an allocation that over-commits, or by    *)
(* `(gc)`); the collector sets every thread's poll flag and waits until    *)
(* each thread is stopped at a poll or is "in native" (running a blocking  *)
(* primitive, which never touches the heap). A thread leaving native code  *)
(* re-checks the phase and waits if a pause is under way.                  *)
(*                                                                         *)
(* Code mapping (rvm/src):                                                 *)
(*   Request      heap::handshake stop_all: a thread that wants a          *)
(*                collection sets every poll flag                          *)
(*                (heap::request_collection) and asks at its own poll      *)
(*   Stop         stop_all once `held` is 0: phase, then poll flags        *)
(*   Poll         interp::safepoint::poll_slow -> heap::safepoint          *)
(*                (handshake::park_at_poll)                                *)
(*   Wake         the wait in park_at_poll returns                         *)
(*   StartCollect heap::handshake stop_all returns (all parked)            *)
(*   Finish       heap::handshake resume                                   *)
(*   Enter/LeaveNative  heap::enter_native / heap::leave_native            *)
(*   Spawn        heap::bind_mutator: a new thread registers parked        *)
(*                ("native") and starts by leaving native code             *)
(*   Exit         heap::unbind_mutator: from native code, once no pause is *)
(*                under way                                                *)
(* All state changes except poll-flag reads happen under one mutex, which *)
(* is what makes each action atomic.                                       *)
(***************************************************************************)
EXTENDS FiniteSets

CONSTANTS Threads, Main

VARIABLES phase,   \* "idle" | "asked" | "stopping" | "collecting"
          poll,    \* [Threads -> BOOLEAN]: take the slow path at the next poll
          st       \* [Threads -> States]

vars == <<phase, poll, st>>

States == {"absent", "run", "stopped", "native", "leaving", "dead"}
Parked == {"stopped", "native", "leaving"}
\* The phases in which a pause holds threads.
Pause == {"stopping", "collecting"}
\* Threads the collector waits for: registered and alive.
Gone == {"absent", "dead"}

TypeOK ==
  /\ phase \in {"idle", "asked", "stopping", "collecting"}
  /\ poll \in [Threads -> BOOLEAN]
  /\ st \in [Threads -> States]

Init ==
  /\ phase = "idle"
  /\ poll = [t \in Threads |-> FALSE]
  /\ st = [t \in Threads |-> IF t = Main THEN "run" ELSE "absent"]

\* An allocation that over-commits, or `(gc)`, asks for a collection.
Request ==
  /\ phase = "idle"
  /\ phase' = "asked"
  /\ UNCHANGED <<poll, st>>

\* The threads that the last pause held run again: until then the next one
\* waits (handshake `held`). Without this a thread that asks for one pause
\* after the other starves them, since a condition variable is not fair.
Stop ==
  /\ phase = "asked"
  /\ \A t \in Threads : st[t] # "stopped"
  /\ phase' = "stopping"
  /\ poll' = [t \in Threads |-> TRUE]
  /\ UNCHANGED st

\* A running thread reaches a poll (Enter or Loop) with its flag set. It
\* waits for a pause that was asked for: `(gc)` returns after a collection.
Poll(t) ==
  /\ st[t] = "run"
  /\ phase # "asked"
  /\ poll[t]
  /\ poll' = [poll EXCEPT ![t] = FALSE]
  /\ st' = [st EXCEPT ![t] = IF phase = "idle" THEN "run" ELSE "stopped"]
  /\ UNCHANGED phase

\* Every thread is parked: the collector runs.
StartCollect ==
  /\ phase = "stopping"
  /\ \A t \in Threads : st[t] \in Parked \cup Gone
  /\ phase' = "collecting"
  /\ UNCHANGED <<poll, st>>

\* The collector is done (handshake::resume). Stopped threads wake up later,
\* one by one; a new pause waits for them.
Finish ==
  /\ phase = "collecting"
  /\ phase' = "idle"
  /\ poll' = [t \in Threads |-> FALSE]
  /\ UNCHANGED st

\* park_at_poll returns once no pause is under way.
Wake(t) ==
  /\ st[t] = "stopped"
  /\ phase \notin Pause
  /\ st' = [st EXCEPT ![t] = "run"]
  /\ UNCHANGED <<phase, poll>>

EnterNative(t) ==
  /\ st[t] = "run"
  /\ st' = [st EXCEPT ![t] = "native"]
  /\ UNCHANGED <<phase, poll>>

\* Leaving native code is two steps: clear the flag, then look at the
\* phase. Between them the collector may start (the thread is still parked).
LeaveNative1(t) ==
  /\ st[t] = "native"
  /\ st' = [st EXCEPT ![t] = "leaving"]
  /\ UNCHANGED <<phase, poll>>

LeaveNative2(t) ==
  /\ st[t] = "leaving"
  /\ st' = [st EXCEPT ![t] = IF phase \in Pause THEN "stopped" ELSE "run"]
  /\ UNCHANGED <<phase, poll>>

\* A running thread starts thread t. Registration is atomic (under the
\* handshake mutex) and the new thread counts as parked until it leaves
\* native code, so it may register in any phase.
Spawn(t) ==
  /\ st[t] = "absent"
  /\ \E u \in Threads : st[u] = "run"
  /\ st' = [st EXCEPT ![t] = "native"]
  /\ UNCHANGED <<phase, poll>>

\* A thread that finished enters native code, then deregisters, waiting
\* for any pause under way to end.
Exit(t) ==
  /\ st[t] = "native"
  /\ phase \notin Pause
  /\ st' = [st EXCEPT ![t] = "dead"]
  /\ UNCHANGED <<phase, poll>>

Next ==
  \/ Request \/ Stop \/ StartCollect \/ Finish
  \/ \E t \in Threads :
       Poll(t) \/ Wake(t) \/ EnterNative(t) \/ LeaveNative1(t) \/ LeaveNative2(t)
       \/ Spawn(t) \/ Exit(t)

\* Running threads keep reaching polls; the collector and threads leaving
\* native code make progress. A thread may stay in native code forever.
Fairness ==
  /\ WF_vars(Stop)
  /\ WF_vars(StartCollect)
  /\ WF_vars(Finish)
  /\ \A t \in Threads : WF_vars(Poll(t)) /\ WF_vars(LeaveNative2(t))
  /\ \A t \in Threads : WF_vars(Wake(t))

Spec == Init /\ [][Next]_vars /\ Fairness

---------------------------------------------------------------------------
\* Safety: no mutator runs Scheme code during a collection.
NoMutatorDuringPause == phase = "collecting" => \A t \in Threads : st[t] # "run"

\* Safety: a thread leaving native code during a pause does not run.
LeaveWaits == \A t \in Threads :
  (st[t] = "leaving" /\ phase \in Pause) => (st'[t] # "run")

\* Liveness: every requested pause starts, and every stopped thread resumes.
PauseStarts == (phase = "asked") ~> (phase = "collecting")
ThreadsResume == \A t \in Threads : (st[t] = "stopped") ~> (st[t] = "run")
=============================================================================
