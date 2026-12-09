----------------------------- MODULE Asyncs -----------------------------
(***************************************************************************)
(* Delivery of asyncs (signal handlers, `system-async-mark` thunks, the    *)
(* after-GC hook) to one thread (docs/architecture.md, "M8 status";        *)
(* docs/final-push.md, M8 step 1).                                         *)
(*                                                                         *)
(* Other threads mark work for the thread in three separate steps:         *)
(* the work is recorded, the notice is set, the poll flag is set and a     *)
(* sleeping thread is woken.  The thread answers a notice at a poll by     *)
(* calling the runner above the frame it interrupts; the runner takes one  *)
(* async at a time and runs it.  An async body is ordinary code: it        *)
(* polls, sleeps, blocks asyncs, or leaves non-locally (a throw to a       *)
(* handler outside the runner).                                            *)
(*                                                                         *)
(* Code mapping:                                                           *)
(*   MarkWork/MarkNotice/MarkPoll  asyncs.rs: the store to signals, flags  *)
(*                or queue, then Interrupt::notify (notice; poll flag and  *)
(*                wake under the links lock)                               *)
(*   Spurious     any other reason for a poll flag (a collection)          *)
(*   Poll         interp::safepoint::poll_slow: block_asyncs == 0 and      *)
(*                Interrupt::noticed; run.rs pushes %rvm-run-asyncs        *)
(*   Take/Done    kernel.scm %rvm-run-asyncs over %rvm-next-async          *)
(*   BodyReturn/BodyEscape  the async returns, or throws past the runner   *)
(*                (the unwind handler in %rvm-run-asyncs)                  *)
(*   Block/Unblock  %rvm-block-asyncs!                                     *)
(*   Sleep/Check  asyncs.rs nap (and the other interruptible waits):       *)
(*                the wake is registered, then `interrupted` is checked    *)
(*                under the lock the wake takes, so MarkPoll cannot fall   *)
(*                between the check and the wait                           *)
(*   Timeout      the wait ends by itself; the kernel runs the runner      *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets

CONSTANTS Markers, MaxDepth

VARIABLES pending,  \* asyncs recorded and not taken
          notice,   \* Interrupt.notice
          poll,     \* the thread's poll flag
          block,    \* block_asyncs (0 or 1 is enough)
          pc,       \* "run" | "check" | "wait"
          depth,    \* runner activations on the stack
          top,      \* the innermost runner: "loop" (about to take) or "body"
          mpc       \* [Markers -> "idle" | "work" | "notice" | "done"]

vars == <<pending, notice, poll, block, pc, depth, top, mpc>>

TypeOK ==
  /\ pending \in 0..Cardinality(Markers)
  /\ notice \in BOOLEAN
  /\ poll \in BOOLEAN
  /\ block \in 0..1
  /\ pc \in {"run", "check", "wait"}
  /\ depth \in 0..MaxDepth
  /\ top \in {"loop", "body"}
  /\ mpc \in [Markers -> {"idle", "work", "notice", "done"}]

Init ==
  /\ pending = 0 /\ notice = FALSE /\ poll = FALSE /\ block = 0
  /\ pc = "run" /\ depth = 0 /\ top = "body"
  /\ mpc = [m \in Markers |-> "idle"]

\* ------------------------------------------------------------ markers
MarkWork(m) ==
  /\ mpc[m] = "idle"
  /\ pending' = pending + 1
  /\ mpc' = [mpc EXCEPT ![m] = "work"]
  /\ UNCHANGED <<notice, poll, block, pc, depth, top>>

MarkNotice(m) ==
  /\ mpc[m] = "work"
  /\ notice' = TRUE
  /\ mpc' = [mpc EXCEPT ![m] = "notice"]
  /\ UNCHANGED <<pending, poll, block, pc, depth, top>>

MarkPoll(m) ==
  /\ mpc[m] = "notice"
  /\ poll' = TRUE
  /\ pc' = IF pc = "wait" THEN "check" ELSE pc
  /\ mpc' = [mpc EXCEPT ![m] = "done"]
  /\ UNCHANGED <<pending, notice, block, depth, top>>

Spurious ==
  /\ poll' = TRUE
  /\ UNCHANGED <<pending, notice, block, pc, depth, top, mpc>>

\* ------------------------------------------------------------- thread
\* Code that is not the runner's own loop: the program, or an async body.
User == pc = "run" /\ (depth = 0 \/ top = "body")

StartRunner ==
  /\ depth' = depth + 1
  /\ top' = "loop"

\* Any poll, the one on entry to the runner included.
Poll ==
  /\ pc = "run" /\ poll
  /\ poll' = FALSE
  /\ IF block = 0 /\ notice
       THEN notice' = FALSE /\ StartRunner
       ELSE UNCHANGED <<notice, depth, top>>
  /\ UNCHANGED <<pending, block, pc, mpc>>

\* The runner takes one async.
Take ==
  /\ pc = "run" /\ depth > 0 /\ top = "loop"
  /\ block = 0 /\ pending > 0
  /\ pending' = pending - 1
  /\ top' = "body"
  /\ UNCHANGED <<notice, poll, block, pc, depth, mpc>>

Pop(d) ==
  /\ depth' = d
  /\ top' = "body"

Done ==
  /\ pc = "run" /\ depth > 0 /\ top = "loop"
  /\ block = 1 \/ pending = 0
  /\ Pop(depth - 1)
  /\ UNCHANGED <<pending, notice, poll, block, pc, mpc>>

BodyReturn ==
  /\ User /\ depth > 0
  /\ top' = "loop"
  /\ UNCHANGED <<pending, notice, poll, block, pc, depth, mpc>>

\* A body that leaves non-locally never comes back to the runner's loop:
\* on the way out the runner announces the asyncs left behind.
BodyEscape ==
  /\ User /\ depth > 0
  /\ \E d \in 0..(depth - 1) : Pop(d)
  /\ IF block = 0 /\ pending > 0
       THEN notice' = TRUE /\ poll' = TRUE
       ELSE UNCHANGED <<notice, poll>>
  /\ UNCHANGED <<pending, block, pc, mpc>>

Block ==
  /\ User /\ block = 0
  /\ block' = 1
  /\ UNCHANGED <<pending, notice, poll, pc, depth, top, mpc>>

Unblock ==
  /\ User /\ block = 1
  /\ block' = 0
  /\ IF pending > 0
       THEN notice' = TRUE /\ poll' = TRUE
       ELSE UNCHANGED <<notice, poll>>
  /\ UNCHANGED <<pending, pc, depth, top, mpc>>

Sleep ==
  /\ User
  /\ pc' = "check"
  /\ UNCHANGED <<pending, notice, poll, block, depth, top, mpc>>

Check ==
  /\ pc = "check"
  /\ IF block = 0 /\ pending > 0
       THEN pc' = "run" /\ StartRunner
       ELSE pc' = "wait" /\ UNCHANGED <<depth, top>>
  /\ UNCHANGED <<pending, notice, poll, block, mpc>>

Timeout ==
  /\ pc = "wait"
  /\ pc' = "run"
  /\ StartRunner
  /\ UNCHANGED <<pending, notice, poll, block, mpc>>

Thread == Poll \/ Take \/ Done \/ BodyReturn \/ BodyEscape \/ Block \/ Unblock
          \/ Sleep \/ Check \/ Timeout

Next == Thread \/ Spurious \/ \E m \in Markers : MarkWork(m) \/ MarkNotice(m) \/ MarkPoll(m)

\* The program is free to do nothing; what must happen is what the
\* runtime does by itself.
Spec == /\ Init /\ [][Next]_vars
        /\ WF_vars(Poll) /\ WF_vars(Take) /\ WF_vars(Done) /\ WF_vars(Check)
        /\ WF_vars(BodyReturn)
        /\ \A m \in Markers : WF_vars(MarkNotice(m)) /\ WF_vars(MarkPoll(m))

\* ---------------------------------------------------------- properties
Marking == \E m \in Markers : mpc[m] \in {"work", "notice"}

\* A thread never sleeps on work it may run, unless the wake is on its way.
NoLostWake == (pc = "wait" /\ block = 0 /\ pending > 0) => Marking

\* Work the program may run is always announced: the next poll answers.
NoLostNotice ==
  (pc = "run" /\ depth = 0 /\ block = 0 /\ pending > 0) => (Marking \/ (notice /\ poll))

\* Work is taken unless the thread blocks asyncs or sleeps through its
\* own choice of blocking them.
Delivered == (pending > 0 /\ block = 0) ~> (pending = 0 \/ block = 1)
=============================================================================
