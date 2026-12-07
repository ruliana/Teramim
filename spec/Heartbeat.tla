--------------------------- MODULE Heartbeat ---------------------------
(***************************************************************************)
(* Latent forks with heartbeat promotion (docs/architecture.md, 10.5;      *)
(* rvm/src/runtime/tasks.rs).                                              *)
(*                                                                         *)
(* A task forks by pushing a latent fork on its own list and going on.     *)
(* Nothing else happens unless a heartbeat arrives: at its next poll the   *)
(* task promotes its oldest latent fork, which makes it stealable. The     *)
(* task joins a fork by claiming it (one compare-and-swap on the fork's    *)
(* state): if the claim succeeds it runs the fork itself; if a thief won,  *)
(* it waits for the thief (running other stolen forks meanwhile, which     *)
(* the model leaves out). A fork can be cancelled (10.6): a fork not yet   *)
(* started never runs, a running one stops at its next poll.               *)
(*                                                                         *)
(* Code mapping:                                                           *)
(*   Fork     tasks::future (%make-future): push latent                    *)
(*   Beat     the heartbeat thread sets the owner's poll flag              *)
(*   Promote  tasks::heartbeat at the owner's poll: oldest latent fork     *)
(*   Steal    tasks::steal: CAS promoted -> running                        *)
(*   Claim    tasks::touch: CAS latent/promoted -> running (inline)        *)
(*   Finish   the runner stores the result: -> done                        *)
(*   Cancel   tasks::cancel: CAS latent/promoted -> cancelled, or flag     *)
(*   Stop     a cancelled runner at its next poll                          *)
(*   Join     tasks::touch returns                                         *)
(***************************************************************************)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS Forks, Thieves

Owner == "owner"
Runners == Thieves \cup {Owner}

VARIABLES st,       \* [Forks -> state]
          latent,   \* the owner's list of latent forks, oldest first
          beat,     \* a heartbeat is pending for the owner
          runner,   \* [Forks -> Runners \cup {"none"}]
          runs,     \* [Forks -> Nat]: times the fork's body started
          flag,     \* [Forks -> BOOLEAN]: cancellation requested
          joined    \* SUBSET Forks: forks whose join returned

vars == <<st, latent, beat, runner, runs, flag, joined>>

States == {"new", "latent", "promoted", "running", "done", "cancelled"}

TypeOK ==
  /\ st \in [Forks -> States]
  /\ latent \in Seq(Forks)
  /\ beat \in BOOLEAN
  /\ runner \in [Forks -> Runners \cup {"none"}]
  /\ runs \in [Forks -> 0..2]
  /\ flag \in [Forks -> BOOLEAN]
  /\ joined \subseteq Forks

Init ==
  /\ st = [f \in Forks |-> "new"]
  /\ latent = <<>>
  /\ beat = FALSE
  /\ runner = [f \in Forks |-> "none"]
  /\ runs = [f \in Forks |-> 0]
  /\ flag = [f \in Forks |-> FALSE]
  /\ joined = {}

Fork(f) ==
  /\ st[f] = "new"
  /\ st' = [st EXCEPT ![f] = "latent"]
  /\ latent' = Append(latent, f)
  /\ UNCHANGED <<beat, runner, runs, flag, joined>>

Beat ==
  /\ ~beat
  /\ beat' = TRUE
  /\ UNCHANGED <<st, latent, runner, runs, flag, joined>>

\* The owner's poll: drop entries that are no longer latent, promote the
\* oldest one that is.
Promote ==
  /\ beat
  /\ beat' = FALSE
  /\ IF latent = <<>>
       THEN UNCHANGED <<st, latent>>
       ELSE LET f == Head(latent)
            IN /\ latent' = Tail(latent)
               /\ st' = IF st[f] = "latent" THEN [st EXCEPT ![f] = "promoted"] ELSE st
  /\ UNCHANGED <<runner, runs, flag, joined>>

Start(f, w) ==
  /\ st' = [st EXCEPT ![f] = "running"]
  /\ runner' = [runner EXCEPT ![f] = w]
  /\ runs' = [runs EXCEPT ![f] = @ + 1]

Idle(w) == \A f \in Forks : runner[f] # w \/ st[f] # "running"

Steal(w, f) ==
  /\ w \in Thieves
  /\ Idle(w)
  /\ st[f] = "promoted"
  /\ Start(f, w)
  /\ UNCHANGED <<latent, beat, flag, joined>>

\* The owner joins f and finds it not started: it runs it inline.
Claim(f) ==
  /\ Idle(Owner)
  /\ st[f] \in {"latent", "promoted"}
  /\ Start(f, Owner)
  /\ UNCHANGED <<latent, beat, flag, joined>>

Finish(f) ==
  /\ st[f] = "running"
  /\ st' = [st EXCEPT ![f] = "done"]
  /\ UNCHANGED <<latent, beat, runner, runs, flag, joined>>

Cancel(f) ==
  /\ st[f] \in {"latent", "promoted", "running"}
  /\ IF st[f] = "running"
       THEN flag' = [flag EXCEPT ![f] = TRUE] /\ UNCHANGED st
       ELSE st' = [st EXCEPT ![f] = "cancelled"] /\ UNCHANGED flag
  /\ UNCHANGED <<latent, beat, runner, runs, joined>>

\* A cancelled runner notices at its next poll.
Stop(f) ==
  /\ st[f] = "running"
  /\ flag[f]
  /\ st' = [st EXCEPT ![f] = "cancelled"]
  /\ UNCHANGED <<latent, beat, runner, runs, flag, joined>>

Join(f) ==
  /\ st[f] \in {"done", "cancelled"}
  /\ f \notin joined
  /\ joined' = joined \cup {f}
  /\ UNCHANGED <<st, latent, beat, runner, runs, flag>>

Next ==
  \/ Beat \/ Promote
  \/ \E f \in Forks :
       \/ Fork(f) \/ Claim(f) \/ Finish(f) \/ Cancel(f) \/ Stop(f) \/ Join(f)
       \/ \E w \in Thieves : Steal(w, f)

Fair ==
  /\ WF_vars(Promote)
  /\ \A f \in Forks : WF_vars(Claim(f)) /\ WF_vars(Finish(f)) /\ WF_vars(Join(f)) /\ WF_vars(Stop(f))

Spec == Init /\ [][Next]_vars /\ Fair

\* Safety. A fork's body starts at most once.
AtMostOnce == \A f \in Forks : runs[f] <= 1

\* A fork that finished ran exactly once; one that never started was
\* cancelled or is still waiting.
DoneRanOnce == \A f \in Forks : st[f] = "done" => runs[f] = 1

\* A join returns only after the fork finished or was cancelled.
JoinAfterEnd == \A f \in joined : st[f] \in {"done", "cancelled"}

\* A runner runs one fork at a time.
OneAtATime ==
  \A f, g \in Forks :
    (f # g /\ st[f] = "running" /\ st[g] = "running") => runner[f] # runner[g]

\* Liveness. Every fork made is eventually joined: the owner claims what
\* nobody stole, so no heartbeat and no thief is needed for progress.
AllJoined == \A f \in Forks : st[f] # "new" ~> f \in joined
=======================================================================
