---------------------------- MODULE Publish ----------------------------
(***************************************************************************)
(* A store and a pin that run at the same time (rvm/src/heap/share.rs).    *)
(*                                                                         *)
(* In HeapTree.tla a store with its barrier is one step, and so is a pin   *)
(* with all that it reaches. In the code they are many. Here each step is  *)
(* one atomic operation of the code, on objects that several tasks hold    *)
(* and that are in one heap above theirs, so that no store into them pins  *)
(* by depth. Steps are taken in one order that all tasks agree on: the     *)
(* code has SeqCst operations and a fence where that matters.              *)
(*                                                                         *)
(* Code mapping:                                                           *)
(*   Check     the first look of share::store                              *)
(*   Write     `write` there, and the fence                                *)
(*   Look      the second look                                             *)
(*   Publish   tree::pin, and a store into what other tasks hold           *)
(*   Direct    a store of what is pinned (tree::store_slow)                *)
(*   Bit/Scan  the two halves of a turn of the loop in share::pin          *)
(* PublishTrace.tla holds real runs against these steps.                   *)
(***************************************************************************)
EXTENDS FiniteSets, TLC

CONSTANTS Objs, Tasks, None,
          Second    \* TRUE: the second look; FALSE: as up to 1.1.8

VARIABLES field,    \* [Objs -> SUBSET Objs]: what each refers to
          pinned,   \* SUBSET Objs
          pc,       \* [Tasks -> {"idle", "write", "look"}]: in a store
          a, x,     \* [Tasks -> Objs \cup {None}]: the store of x into a
          todo,     \* [Tasks -> SUBSET Objs]: the stack of the pin that runs
          scan      \* [Tasks -> Objs \cup {None}]: has its bit, to be scanned

vars == <<field, pinned, pc, a, x, todo, scan>>

Init ==
  /\ field = [o \in Objs |-> {}]
  /\ pinned = {}
  /\ pc = [t \in Tasks |-> "idle"]
  /\ a = [t \in Tasks |-> None] /\ x = [t \in Tasks |-> None]
  /\ todo = [t \in Tasks |-> {}]
  /\ scan = [t \in Tasks |-> None]

Pinning(t) == todo[t] # {} \/ scan[t] # None
Idle(t) == pc[t] = "idle" /\ ~Pinning(t)

Publish(t, o) ==
  /\ Idle(t)
  /\ todo' = [todo EXCEPT ![t] = {o}]
  /\ UNCHANGED <<field, pinned, pc, a, x, scan>>

Check(t, o, p) ==
  /\ Idle(t)
  /\ pc' = [pc EXCEPT ![t] = "write"]
  /\ a' = [a EXCEPT ![t] = o] /\ x' = [x EXCEPT ![t] = p]
  /\ todo' = [todo EXCEPT ![t] = IF o \in pinned THEN {p} ELSE {}]
  /\ UNCHANGED <<field, pinned, scan>>

\* (The objects of the model have one slot: a store leaves nothing else.)
Write(t) ==
  /\ pc[t] = "write" /\ ~Pinning(t)
  /\ field' = [field EXCEPT ![a[t]] = {x[t]}]
  /\ pc' = [pc EXCEPT ![t] = IF Second THEN "look" ELSE "idle"]
  /\ UNCHANGED <<pinned, a, x, todo, scan>>

Direct(t, o, p) ==
  /\ Idle(t) /\ p \in pinned
  /\ field' = [field EXCEPT ![o] = {p}]
  /\ UNCHANGED <<pinned, pc, a, x, todo, scan>>

Look(t) ==
  /\ pc[t] = "look" /\ ~Pinning(t)
  /\ pc' = [pc EXCEPT ![t] = "idle"]
  /\ todo' = [todo EXCEPT ![t] = IF a[t] \in pinned THEN {x[t]} ELSE {}]
  /\ UNCHANGED <<field, pinned, a, x, scan>>

Bit(t) ==
  /\ scan[t] = None
  /\ \E o \in todo[t] :
       /\ todo' = [todo EXCEPT ![t] = @ \ {o}]
       /\ scan' = [scan EXCEPT ![t] = IF o \in pinned THEN None ELSE o]
       /\ pinned' = pinned \cup {o}
  /\ UNCHANGED <<field, pc, a, x>>

Scan(t) ==
  /\ scan[t] # None
  /\ todo' = [todo EXCEPT ![t] = @ \cup field[scan[t]]]
  /\ scan' = [scan EXCEPT ![t] = None]
  /\ UNCHANGED <<field, pinned, pc, a, x>>

Next == \E t \in Tasks :
  \/ Write(t) \/ Look(t) \/ Bit(t) \/ Scan(t)
  \/ \E o \in Objs : Publish(t, o) \/ \E p \in Objs : Check(t, o, p) \/ Direct(t, o, p)

Spec == Init /\ [][Next]_vars

Symmetry == Permutations(Objs) \cup Permutations(Tasks)

\* What a pinned object refers to is pinned, unless a task is at it. (Tasks
\* collect at polls, and no poll is inside a store or a pin.)
PinsClosed ==
  \A o \in pinned : field[o] \subseteq pinned \/ \E t \in Tasks : ~Idle(t)
=======================================================================
