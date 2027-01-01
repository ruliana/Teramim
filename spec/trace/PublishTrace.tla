-------------------------- MODULE PublishTrace --------------------------
(***************************************************************************)
(* A real run held against Publish.tla. `Trace` (module TraceData, made by *)
(* tests/trace.py) is the log of a build with the feature `trace`: each    *)
(* operation that rvm/src/heap/share.rs did, in order, with what it found. *)
(* Each line must be a step of Publish that finds the same. TLC stops with *)
(* `Accepted` violated at the first line that is none.                     *)
(*                                                                         *)
(* What the log adds to Publish: objects have many slots; a task changes   *)
(* its own new objects without a line (their slots are read when they get  *)
(* their bit); a slot can lose a reference without a line (a number was    *)
(* stored); objects leave when their heap becomes global or they die.      *)
(***************************************************************************)
EXTENDS Publish, Sequences, Naturals, TraceData

VARIABLES i,        \* the next line
          asked     \* [Tasks -> <<>> or <<o, p>>]: the store that begins

Here == Trace[i]
T == Here.t
O == Here.o
Same(vs) == UNCHANGED vs

Store == Here.k = "store" /\ Idle(T) /\ asked' = [asked EXCEPT ![T] = <<O, Here.x>>] /\ Same(vars)

Begin == Here.k = "publish" /\ Publish(T, O) /\ Same(asked)

\* A look: the first or second of a store, or the one before a bit.
First(found) == /\ asked[T] # <<>> /\ asked[T][1] = O /\ found = (O \in pinned)
                /\ Check(T, O, asked[T][2]) /\ asked' = [asked EXCEPT ![T] = <<>>]
Again(found) == asked[T] = <<>> /\ pc[T] = "look" /\ a[T] = O /\ found = (O \in pinned) /\ Look(T) /\ Same(asked)
Turn(found) ==
  /\ O \in todo[T] /\ scan[T] = None /\ found = (O \in pinned) /\ Same(asked)
  /\ IF found THEN todo' = [todo EXCEPT ![T] = @ \ {O}] /\ Same(<<field, pinned, pc, a, x, scan>>)
              ELSE Same(vars)
LookAt == Here.k = "look" /\ (First(Here.b) \/ Again(Here.b) \/ Turn(Here.b))

\* Not in a task heap (any more): nothing to pin.
NoPin ==
  /\ Here.k = "none" /\ O \notin pinned
  /\ \/ First(FALSE) \/ Again(FALSE)
     \/ /\ asked[T] = <<>> /\ ~(pc[T] = "look" /\ a[T] = O /\ ~Pinning(T)) /\ todo' = [todo EXCEPT ![T] = @ \ {O}]
        /\ Same(<<field, pinned, pc, a, x, scan, asked>>)

GetBit ==
  /\ Here.k = "bit" /\ O \in todo[T] /\ scan[T] = None /\ Here.b = (O \notin pinned)
  /\ todo' = [todo EXCEPT ![T] = @ \ {O}]
  /\ scan' = [scan EXCEPT ![T] = IF Here.b THEN O ELSE None]
  /\ pinned' = pinned \cup {O}
  /\ field' = IF Here.b THEN [field EXCEPT ![O] = Here.r] ELSE field
  /\ Same(<<pc, a, x, asked>>)

Scanned ==
  /\ Here.k = "scan" /\ scan[T] = O /\ Here.r \subseteq field[O]
  /\ todo' = [todo EXCEPT ![T] = @ \cup Here.r]
  /\ scan' = [scan EXCEPT ![T] = None]
  /\ field' = [field EXCEPT ![O] = Here.r]
  /\ Same(<<pinned, pc, a, x, asked>>)

\* The write of a store, or one of a pinned (or global) object by itself.
Written ==
  /\ Here.k = "write" /\ ~Pinning(T) /\ asked[T] = <<>>
  /\ O \in pinned => Here.r \subseteq field[O] \cup {Here.x}
  /\ field' = [field EXCEPT ![O] = Here.r]
  /\ \/ pc[T] = "write" /\ a[T] = O /\ x[T] = Here.x /\ pc' = [pc EXCEPT ![T] = "look"]
     \/ pc[T] = "idle" /\ (Here.x \in Here.r => Here.x \in pinned) /\ Same(pc)
  /\ Same(<<pinned, a, x, todo, scan, asked>>)

Left ==
  /\ Here.k = "join"
  /\ pinned' = pinned \ Here.r
  /\ field' = [o \in Objs |-> IF o \in Here.r THEN {} ELSE field[o] \ Here.r]
  /\ Same(<<pc, a, x, todo, scan, asked>>)

TraceInit == Init /\ i = 1 /\ asked = [t \in Tasks |-> <<>>]
TraceNext ==
  /\ i <= Len(Trace)
  /\ Store \/ Begin \/ LookAt \/ NoPin \/ GetBit \/ Scanned \/ Written \/ Left
  /\ i' = i + 1
TraceSpec == TraceInit /\ [][TraceNext]_<<vars, i, asked>>

Accepted == i <= Len(Trace) => ENABLED TraceNext
=============================================================================
