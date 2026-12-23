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
(*   Request      heap::handshake stop_all: phase, then poll flags         *)
(*   Poll         interp::safepoint::poll_slow -> heap::safepoint          *)
(*                (handshake::park_at_poll)                                *)
(*   RequestGC/WakeRequester  not taken by the heap tree: a thread that    *)
(*                wants a collection sets every poll flag                  *)
(*                (heap::request_collection) and parks at its own poll     *)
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

VARIABLES phase,   \* "idle" | "stopping" | "collecting"
          poll,    \* [Threads -> BOOLEAN]: take the slow path at the next poll
          st,      \* [Threads -> States]
          fin      \* [Threads -> BOOLEAN]: a collection finished since the
                   \* thread blocked as requester (handshake `done` moved)

vars == <<phase, poll, st, fin>>

States == {"absent", "run", "stopped", "blocked", "native", "leaving", "dead"}
Parked == {"stopped", "blocked", "native", "leaving"}
\* Threads the collector waits for: registered and alive.
Gone == {"absent", "dead"}

TypeOK ==
  /\ phase \in {"idle", "stopping", "collecting"}
  /\ poll \in [Threads -> BOOLEAN]
  /\ st \in [Threads -> States]
  /\ fin \in [Threads -> BOOLEAN]

Init ==
  /\ phase = "idle"
  /\ poll = [t \in Threads |-> FALSE]
  /\ st = [t \in Threads |-> IF t = Main THEN "run" ELSE "absent"]
  /\ fin = [t \in Threads |-> FALSE]

\* The threads that the last pause held run again: until then the next one
\* waits (handshake `held`). Without this a thread that asks for one pause
\* after the other starves them, since a condition variable is not fair.
NoneHeld == \A t \in Threads : st[t] \notin {"stopped", "blocked"}

\* An allocation that over-commits asks for a collection.
Request ==
  /\ phase = "idle"
  /\ NoneHeld
  /\ phase' = "stopping"
  /\ poll' = [t \in Threads |-> TRUE]
  /\ UNCHANGED <<st, fin>>

\* A thread at a poll asks for a collection (`(gc)`, GC stress) and blocks
\* until one has finished.
RequestGC(t) ==
  /\ st[t] = "run"
  /\ phase = "idle"
  /\ NoneHeld
  /\ phase' = "stopping"
  /\ poll' = [u \in Threads |-> u # t]
  /\ st' = [st EXCEPT ![t] = "blocked"]
  /\ fin' = [fin EXCEPT ![t] = FALSE]

\* A running thread reaches a poll (Enter or Loop) with its flag set.
Poll(t) ==
  /\ st[t] = "run"
  /\ poll[t]
  /\ poll' = [poll EXCEPT ![t] = FALSE]
  /\ st' = [st EXCEPT ![t] = IF phase = "idle" THEN "run" ELSE "stopped"]
  /\ UNCHANGED <<phase, fin>>

\* Every thread is parked: the collector runs.
StartCollect ==
  /\ phase = "stopping"
  /\ \A t \in Threads : st[t] \in Parked \cup Gone
  /\ phase' = "collecting"
  /\ UNCHANGED <<poll, st, fin>>

\* The collector is done (handshake::resume): the phase is idle and the
\* requesters' `done` has moved. Stopped threads wake up later, one by one;
\* a new pause waits for them.
Finish ==
  /\ phase = "collecting"
  /\ phase' = "idle"
  /\ fin' = [t \in Threads |-> IF st[t] = "blocked" THEN TRUE ELSE fin[t]]
  /\ poll' = [t \in Threads |-> FALSE]
  /\ UNCHANGED st

\* park_at_poll returns once no pause is under way.
Wake(t) ==
  /\ st[t] = "stopped"
  /\ phase = "idle"
  /\ st' = [st EXCEPT ![t] = "run"]
  /\ UNCHANGED <<phase, poll, fin>>

\* A blocked requester returns once its collection finished and no other pause
\* is under way. (Returning on `fin` alone let a requester that woke late
\* run during the next pause, which still counted it as parked.)
WakeRequester(t) ==
  /\ st[t] = "blocked"
  /\ fin[t]
  /\ phase = "idle"
  /\ st' = [st EXCEPT ![t] = "run"]
  /\ UNCHANGED <<phase, poll, fin>>

EnterNative(t) ==
  /\ st[t] = "run"
  /\ st' = [st EXCEPT ![t] = "native"]
  /\ UNCHANGED <<phase, poll, fin>>

\* Leaving native code is two steps: clear the flag, then look at the
\* phase. Between them the collector may start (the thread is still parked).
LeaveNative1(t) ==
  /\ st[t] = "native"
  /\ st' = [st EXCEPT ![t] = "leaving"]
  /\ UNCHANGED <<phase, poll, fin>>

LeaveNative2(t) ==
  /\ st[t] = "leaving"
  /\ st' = [st EXCEPT ![t] = IF phase = "idle" THEN "run" ELSE "stopped"]
  /\ UNCHANGED <<phase, poll, fin>>

\* A running thread starts thread t. Registration is atomic (under the
\* handshake mutex) and the new thread counts as parked until it leaves
\* native code, so it may register in any phase.
Spawn(t) ==
  /\ st[t] = "absent"
  /\ \E u \in Threads : st[u] = "run"
  /\ st' = [st EXCEPT ![t] = "native"]
  /\ UNCHANGED <<phase, poll, fin>>

\* A thread that finished enters native code, then deregisters, waiting
\* for any pause under way to end.
Exit(t) ==
  /\ st[t] = "native"
  /\ phase = "idle"
  /\ st' = [st EXCEPT ![t] = "dead"]
  /\ UNCHANGED <<phase, poll, fin>>

Next ==
  \/ Request \/ StartCollect \/ Finish
  \/ \E t \in Threads :
       Poll(t) \/ RequestGC(t) \/ Wake(t) \/ WakeRequester(t) \/ EnterNative(t) \/ LeaveNative1(t) \/ LeaveNative2(t)
       \/ Spawn(t) \/ Exit(t)

\* Running threads keep reaching polls; the collector and threads leaving
\* native code make progress. A thread may stay in native code forever.
Fairness ==
  /\ WF_vars(StartCollect)
  /\ WF_vars(Finish)
  /\ \A t \in Threads : WF_vars(Poll(t)) /\ WF_vars(LeaveNative2(t))
  /\ \A t \in Threads : WF_vars(Wake(t)) /\ WF_vars(WakeRequester(t))

Spec == Init /\ [][Next]_vars /\ Fairness

---------------------------------------------------------------------------
\* Safety: no mutator runs Scheme code during a collection.
NoMutatorDuringPause == phase = "collecting" => \A t \in Threads : st[t] # "run"

\* Safety: a thread leaving native code during a pause does not run.
LeaveWaits == \A t \in Threads :
  (st[t] = "leaving" /\ phase # "idle") => (st'[t] # "run")

\* Liveness: every requested pause starts, and every stopped thread resumes.
PauseStarts == (phase = "stopping") ~> (phase = "collecting")
ThreadsResume == \A t \in Threads : (st[t] \in {"stopped", "blocked"}) ~> (st[t] = "run")
=============================================================================
