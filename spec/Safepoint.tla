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
(*   Request      heap::mmtk  stop_all_mutators: phase, then poll flags    *)
(*   Poll         interp::safepoint::poll_slow -> heap::safepoint          *)
(*   StartCollect heap::mmtk  stop_all_mutators returns (all parked)       *)
(*   Finish       heap::mmtk  resume_mutators                              *)
(*   Enter/LeaveNative  heap::enter_native / heap::leave_native            *)
(* All state changes except poll-flag reads happen under one mutex, which *)
(* is what makes each action atomic.                                       *)
(***************************************************************************)
EXTENDS FiniteSets

CONSTANT Threads

VARIABLES phase,   \* "idle" | "stopping" | "collecting"
          poll,    \* [Threads -> BOOLEAN]: take the slow path at the next poll
          st       \* [Threads -> {"run", "stopped", "native", "leaving"}]

vars == <<phase, poll, st>>

Parked == {"stopped", "native", "leaving"}

TypeOK ==
  /\ phase \in {"idle", "stopping", "collecting"}
  /\ poll \in [Threads -> BOOLEAN]
  /\ st \in [Threads -> {"run", "stopped", "native", "leaving"}]

Init ==
  /\ phase = "idle"
  /\ poll = [t \in Threads |-> FALSE]
  /\ st = [t \in Threads |-> "run"]

\* Any thread (or the collector) asks for a collection.
Request ==
  /\ phase = "idle"
  /\ phase' = "stopping"
  /\ poll' = [t \in Threads |-> TRUE]
  /\ UNCHANGED st

\* A running thread reaches a poll (Enter or Loop) with its flag set.
Poll(t) ==
  /\ st[t] = "run"
  /\ poll[t]
  /\ poll' = [poll EXCEPT ![t] = FALSE]
  /\ st' = [st EXCEPT ![t] = IF phase = "idle" THEN "run" ELSE "stopped"]
  /\ UNCHANGED phase

\* Every thread is parked: the collector runs.
StartCollect ==
  /\ phase = "stopping"
  /\ \A t \in Threads : st[t] \in Parked
  /\ phase' = "collecting"
  /\ UNCHANGED <<poll, st>>

\* The collector is done: stopped threads resume.
Finish ==
  /\ phase = "collecting"
  /\ phase' = "idle"
  /\ st' = [t \in Threads |-> IF st[t] = "stopped" THEN "run" ELSE st[t]]
  /\ poll' = [t \in Threads |-> FALSE]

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
  /\ st' = [st EXCEPT ![t] = IF phase = "idle" THEN "run" ELSE "stopped"]
  /\ UNCHANGED <<phase, poll>>

Next ==
  \/ Request \/ StartCollect \/ Finish
  \/ \E t \in Threads :
       Poll(t) \/ EnterNative(t) \/ LeaveNative1(t) \/ LeaveNative2(t)

\* Running threads keep reaching polls; the collector and threads leaving
\* native code make progress. A thread may stay in native code forever.
Fairness ==
  /\ WF_vars(StartCollect)
  /\ WF_vars(Finish)
  /\ \A t \in Threads : WF_vars(Poll(t)) /\ WF_vars(LeaveNative2(t))

Spec == Init /\ [][Next]_vars /\ Fairness

---------------------------------------------------------------------------
\* Safety: no mutator runs Scheme code during a collection.
NoMutatorDuringPause == phase = "collecting" => \A t \in Threads : st[t] # "run"

\* Safety: a thread leaving native code during a pause does not run.
LeaveWaits == \A t \in Threads :
  (st[t] = "leaving" /\ phase # "idle") => (st'[t] # "run")

\* Liveness: every requested pause starts, and every stopped thread resumes.
PauseStarts == (phase = "stopping") ~> (phase = "collecting")
ThreadsResume == \A t \in Threads : (st[t] = "stopped") ~> (st[t] = "run")
=============================================================================
