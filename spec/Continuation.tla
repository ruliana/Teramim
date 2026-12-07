------------------------- MODULE Continuation -------------------------
(***************************************************************************)
(* A captured stack slice handed between threads (docs/architecture.md,   *)
(* sections 7.3 and 10.7).                                                 *)
(*                                                                         *)
(* `call-with-prompt`/`abort-to-prompt` capture the frames between the     *)
(* prompt and the abort into a heap object (a slice). Any thread holding   *)
(* the continuation may resume it.                                         *)
(*   - A multi-shot slice (Guile's composable continuations, the default)  *)
(*     is immutable once captured: resuming copies its frames onto the     *)
(*     resuming thread's own stack, and the copy is what runs and mutates. *)
(*   - A one-shot slice (Fibers' suspend/resume) hands its frames over     *)
(*     without a copy. Resuming claims it with one compare-and-swap from   *)
(*     "ready" to "taken"; a second resume, on any thread, fails.          *)
(*                                                                         *)
(* Code mapping (rvm/src/interp/control.rs):                               *)
(*   Capture      capture (frames copied out, then the object returned)    *)
(*   ResumeMulti  call, continuation case: frames copied onto the stack    *)
(*   Claim        not implemented yet: one-shot slices arrive with Fibers  *)
(*                (M5); the model fixes the protocol they must follow.     *)
(*   Run/Finish   the interpreter running the resumed frames               *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets

CONSTANTS Threads, Slices, OneShot  \* OneShot \subseteq Slices

VARIABLES
  state,     \* [Slices -> {"none","ready","taken"}]
  frames,    \* [Slices -> Nat]: version of the slice's frame contents
  run,       \* [Threads -> Slices \cup {"none"}]: slice the thread runs
  inplace,   \* [Threads -> BOOLEAN]: running the slice's own frames (one-shot)
  copy,      \* [Threads -> Nat]: version of the thread's private copy
  failed     \* [Threads -> Nat]: resumes rejected because already taken

vars == <<state, frames, run, inplace, copy, failed>>

Init ==
  /\ state = [s \in Slices |-> "none"]
  /\ frames = [s \in Slices |-> 0]
  /\ run = [t \in Threads |-> "none"]
  /\ inplace = [t \in Threads |-> FALSE]
  /\ copy = [t \in Threads |-> 0]
  /\ failed = [t \in Threads |-> 0]

\* Some thread captures slice s (the slice is complete before it is shared).
Capture(s) ==
  /\ state[s] = "none"
  /\ state' = [state EXCEPT ![s] = "ready"]
  /\ UNCHANGED <<frames, run, inplace, copy, failed>>

\* Resume a multi-shot slice: copy its frames, never touch the original.
ResumeMulti(t, s) ==
  /\ s \notin OneShot
  /\ state[s] = "ready"
  /\ run[t] = "none"
  /\ run' = [run EXCEPT ![t] = s]
  /\ inplace' = [inplace EXCEPT ![t] = FALSE]
  /\ copy' = [copy EXCEPT ![t] = frames[s]]
  /\ UNCHANGED <<state, frames, failed>>

\* Resume a one-shot slice: CAS ready -> taken, then run it in place.
Claim(t, s) ==
  /\ s \in OneShot
  /\ run[t] = "none"
  /\ state[s] # "none"
  /\ IF state[s] = "ready"
       THEN /\ state' = [state EXCEPT ![s] = "taken"]
            /\ run' = [run EXCEPT ![t] = s]
            /\ inplace' = [inplace EXCEPT ![t] = TRUE]
            /\ UNCHANGED failed
       ELSE /\ failed' = [failed EXCEPT ![t] = @ + 1]   \* error raised
            /\ UNCHANGED <<state, run, inplace>>
  /\ failed[t] < 1
  /\ UNCHANGED <<frames, copy>>

\* The running code writes to its frames (local variables, return slots).
Step(t) ==
  /\ run[t] # "none"
  /\ IF inplace[t]
       THEN /\ frames' = [frames EXCEPT ![run[t]] = @ + 1]
            /\ UNCHANGED copy
       ELSE /\ copy' = [copy EXCEPT ![t] = @ + 1]
            /\ UNCHANGED frames
  /\ frames[run[t]] < 2 /\ copy[t] < 2
  /\ UNCHANGED <<state, run, inplace, failed>>

Finish(t) ==
  /\ run[t] # "none"
  /\ run' = [run EXCEPT ![t] = "none"]
  /\ inplace' = [inplace EXCEPT ![t] = FALSE]
  /\ copy' = [copy EXCEPT ![t] = 0]
  /\ UNCHANGED <<state, frames, failed>>

Next ==
  \/ \E s \in Slices : Capture(s)
  \/ \E t \in Threads, s \in Slices : ResumeMulti(t, s) \/ Claim(t, s)
  \/ \E t \in Threads : Step(t) \/ Finish(t)

Spec == Init /\ [][Next]_vars

----------------------------------------------------------------------------
TypeOK ==
  /\ state \in [Slices -> {"none", "ready", "taken"}]
  /\ run \in [Threads -> Slices \cup {"none"}]

\* At most one thread runs a one-shot slice, ever (a taken slice is never
\* resumed again).
OneShotExclusive ==
  \A s \in OneShot :
    Cardinality({t \in Threads : run[t] = s}) <= 1

\* A multi-shot slice is never mutated in place.
MultiShotImmutable == \A s \in Slices \ OneShot : frames[s] = 0

\* Only a one-shot slice's claimant runs it in place.
InPlaceOnlyOneShot == \A t \in Threads : inplace[t] => run[t] \in OneShot
=============================================================================
