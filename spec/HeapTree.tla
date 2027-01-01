--------------------------- MODULE HeapTree ---------------------------
(***************************************************************************)
(* The heap tree of the parallel runtime (docs/architecture.md, 10.2 and   *)
(* 10.3; rvm/src/heap/tree.rs).                                            *)
(*                                                                         *)
(* One heap per task. A task that forks leaves its heap ("r") to its two   *)
(* children ("a", "b"), which allocate in heaps of their own; a child that *)
(* finishes merges its heap into the parent's. A running task may collect  *)
(* its own heap at any time without stopping the other (LocalGC): it       *)
(* traces from its roots and from the pinned objects of its heap, through  *)
(* objects of its own heap only, and frees the rest of that heap.          *)
(*                                                                         *)
(* A task that makes a fork goes on in a new heap below its own ("c" below *)
(* "a"), into which it is folded back after the join.                      *)
(*                                                                         *)
(* What makes that safe is the write barrier: a store that makes object b  *)
(* reachable from a shallower heap, or from a pinned object or a global    *)
(* variable, pins b and everything reachable from b (pin on publish).      *)
(*                                                                         *)
(* Code mapping:                                                           *)
(*   Fork      tree::split + tree::task_begin (a promoted fork)            *)
(*   Split     tree::split (the task's fork is promoted)                   *)
(*   Fold      tree::collapse                                              *)
(*   Finish    tree::task_end / merge: block lists appended, no copying    *)
(*   Alloc     heap::alloc_words in the task's heap                        *)
(*   Store     object::set -> tree::store -> tree::pin; the steps inside   *)
(*             are in Publish.tla                                          *)
(*   Publish   heap::publish; a store into a top-level variable            *)
(*   LocalGC   tree::local_collect                                         *)
(*   GlobalGC  tree::global_collect (every task stopped)                   *)
(***************************************************************************)
EXTENDS FiniteSets, Naturals, TLC

CONSTANTS Objs,     \* object identities (addresses)
          Barrier,  \* TRUE: the write barrier pins; FALSE shows the bug
          Whole     \* TRUE: a pin takes all that is reachable; FALSE (up to
                    \* 1.1.8): what is no deeper than the store's target stays
                    \* out, and a later Publish does not look behind a pin

Heaps == {"r", "a", "b", "c"}
Kids == {"a", "b"}
Depth(h) == CASE h = "r" -> 0 [] h = "c" -> 2 [] OTHER -> 1
Anc(h) == IF h = "c" THEN {"c", "a", "r"} ELSE {h, "r"}

VARIABLES mode,    \* "seq": r's task runs alone. "par": the children run
          home,    \* [Objs -> Heaps \cup {"free"}]: the heap that holds it
          fields,  \* [Objs -> SUBSET Objs]: what it points to
          pinned,  \* SUBSET Objs
          roots,   \* [Heaps -> SUBSET Objs]: the stack of the heap's task
          fin,     \* SUBSET Kids: children that have finished
          globals, \* SUBSET Objs: what top-level variables hold
          below    \* BOOLEAN: the task of "a" goes on in "c"

vars == <<mode, home, fields, pinned, roots, fin, globals, below>>

Running == IF mode = "seq" THEN {"r"}
           ELSE {IF k = "a" /\ below THEN "c" ELSE k : k \in Kids \ fin}

TypeOK ==
  /\ mode \in {"seq", "par"}
  /\ home \in [Objs -> Heaps \cup {"free"}]
  /\ fields \in [Objs -> SUBSET Objs]
  /\ pinned \subseteq Objs
  /\ roots \in [Heaps -> SUBSET Objs]
  /\ fin \subseteq Kids
  /\ globals \subseteq Objs
  /\ below \in BOOLEAN

RECURSIVE Close(_)
Close(S) == LET N == S \cup UNION {fields[o] : o \in S}
            IN IF N = S THEN S ELSE Close(N)

\* What a publishing store pins (tree::pin): from S, through objects
\* below the root heap only. Root-heap objects need no pin: every task's
\* heap is below the root, so a store into them publishes by depth, and
\* the root heap is only collected with every task stopped.
\* The base heap of a raw thread or of a fiber scheduler thread (depth
\* 0, a global heap in tree.rs) is part of "r" in this model: it is collected
\* only with every task stopped, its objects are never pinned, and a
\* store into one of them from another heap publishes like a store into
\* the root heap. How detached heaps and abandoned forks change the
\* tree's shape is checked in HeapTreeDynamics.tla.
RECURSIVE CloseDeep(_, _)
CloseDeep(S, d) ==
  LET D == {o \in S : Depth(home[o]) > d /\ o \notin pinned}
      N == D \cup {p \in UNION {fields[o] : o \in D} : Depth(home[p]) > d /\ p \notin pinned}
  IN IF N = D THEN D ELSE CloseDeep(N, d)

\* What a local collection of heap h marks: from S, through objects of h.
RECURSIVE CloseIn(_, _)
CloseIn(S, h) ==
  LET N == S \cup {f \in UNION {fields[o] : o \in S} : home[f] = h}
  IN IF N = S THEN S ELSE CloseIn(N, h)

Init ==
  /\ mode = "seq"
  /\ home = [o \in Objs |-> "free"]
  /\ fields = [o \in Objs |-> {}]
  /\ pinned = {}
  /\ roots = [h \in Heaps |-> {}]
  /\ fin = {}
  /\ globals = {}
  /\ below = FALSE

Alloc(t, o) ==
  /\ t \in Running
  /\ home[o] = "free"
  /\ \E S \in SUBSET roots[t] :
       fields' = [fields EXCEPT ![o] = S]
  /\ home' = [home EXCEPT ![o] = t]
  /\ roots' = [roots EXCEPT ![t] = @ \cup {o}]
  /\ UNCHANGED <<mode, pinned, fin, globals, below>>

Load(t, a, b) ==
  /\ t \in Running
  /\ a \in roots[t]
  /\ b \in fields[a]
  /\ roots' = [roots EXCEPT ![t] = @ \cup {b}]
  /\ UNCHANGED <<mode, home, fields, pinned, fin, globals, below>>

\* tree::barrier_slow: the store publishes b when a is pinned or lives in
\* a shallower heap. No barrier in sequential mode.
Publishes(a, b) == mode = "par" /\ (a \in pinned \/ Depth(home[a]) < Depth(home[b]))
Above(a) == IF Whole \/ a \in pinned THEN 0 ELSE Depth(home[a])

Store(t, a, b) ==
  /\ t \in Running
  /\ a \in roots[t]
  /\ b \in roots[t]
  /\ fields' = [fields EXCEPT ![a] = @ \cup {b}]
  /\ pinned' = IF Barrier /\ Publishes(a, b) THEN pinned \cup CloseDeep({b}, Above(a)) ELSE pinned
  /\ UNCHANGED <<mode, home, roots, fin, globals, below>>

Publish(t, o) ==
  /\ t \in Running
  /\ o \in roots[t]
  /\ globals' = globals \cup {o}
  /\ pinned' = IF Barrier /\ mode = "par" THEN pinned \cup CloseDeep({o}, 0) ELSE pinned
  /\ UNCHANGED <<mode, home, fields, roots, fin, below, globals, below>>

ReadGlobal(t, o) ==
  /\ t \in Running
  /\ o \in globals
  /\ roots' = [roots EXCEPT ![t] = @ \cup {o}]
  /\ UNCHANGED <<mode, home, fields, pinned, fin, globals, below>>

Erase(t, a, b) ==
  /\ t \in Running
  /\ a \in roots[t]
  /\ b \in fields[a]
  /\ fields' = [fields EXCEPT ![a] = @ \ {b}]
  /\ UNCHANGED <<mode, home, pinned, roots, fin, globals, below>>

Drop(t, o) ==
  /\ t \in Running
  /\ o \in roots[t]
  /\ roots' = [roots EXCEPT ![t] = @ \ {o}]
  /\ UNCHANGED <<mode, home, fields, pinned, fin, globals, below>>

Free(dead) ==
  /\ home' = [o \in Objs |-> IF o \in dead THEN "free" ELSE home[o]]
  /\ fields' = [o \in Objs |-> IF o \in dead THEN {} ELSE fields[o]]

\* A promoted fork: both children start from what the parent can reach.
Fork ==
  /\ mode = "seq"
  /\ mode' = "par"
  /\ roots' = [roots EXCEPT !["a"] = roots["r"], !["b"] = roots["r"]]
  /\ fin' = {}
  /\ UNCHANGED <<home, fields, pinned, globals, below>>

\* The task of "a" promotes a fork and goes on in a heap below its own;
\* after the join it is folded back.
Split ==
  /\ "a" \in Running
  /\ below' = TRUE
  /\ roots' = [roots EXCEPT !["c"] = roots["a"], !["a"] = {}]
  /\ UNCHANGED <<mode, home, fields, pinned, fin, globals>>

Fold ==
  /\ "c" \in Running
  /\ below' = FALSE
  /\ home' = [o \in Objs |-> IF home[o] = "c" THEN "a" ELSE home[o]]
  /\ roots' = [roots EXCEPT !["a"] = roots["c"], !["c"] = {}]
  /\ UNCHANGED <<mode, fields, pinned, fin, globals>>

\* A child is done: its heap becomes part of the parent's, its result
\* (what it still holds) goes to the parent's task.
Finish(c) ==
  /\ mode = "par"
  /\ c \in Running \cap Kids
  /\ home' = [o \in Objs |-> IF home[o] = c THEN "r" ELSE home[o]]
  /\ roots' = [roots EXCEPT !["r"] = @ \cup roots[c], ![c] = {}]
  /\ fin' = fin \cup {c}
  /\ mode' = IF fin' = Kids THEN "seq" ELSE "par"
  \* Back to one task: nothing is shared any more, pins start over
  \* (tree::merge clears them when the last task heap is merged).
  /\ pinned' = IF fin' = Kids THEN {} ELSE pinned
  /\ UNCHANGED <<fields, globals, below>>

\* A task collects its own leaf heap while the other task runs.
LocalGC(t) ==
  /\ mode = "par"
  /\ t \in Running
  /\ LET live == CloseIn({o \in roots[t] \cup pinned : home[o] = t}, t)
         dead == {o \in Objs : home[o] = t /\ o \notin live}
     IN /\ Free(dead)
        /\ pinned' = pinned \ dead
  /\ UNCHANGED <<mode, roots, fin, globals, below>>

\* Every task is stopped.
GlobalGC ==
  /\ LET live == Close(globals \cup UNION {roots[h] : h \in Heaps})
         dead == {o \in Objs : home[o] # "free" /\ o \notin live}
     IN /\ Free(dead)
        /\ pinned' = pinned \ dead
  /\ UNCHANGED <<mode, roots, fin, globals, below>>

Next ==
  \/ Fork \/ Split \/ Fold
  \/ GlobalGC
  \/ \E c \in Kids : Finish(c)
  \/ \E t \in Heaps :
       \/ LocalGC(t)
       \/ \E o \in Objs : Alloc(t, o) \/ Drop(t, o) \/ Publish(t, o) \/ ReadGlobal(t, o)
       \/ \E a, b \in Objs : Load(t, a, b) \/ Store(t, a, b) \/ Erase(t, a, b)

Spec == Init /\ [][Next]_vars

\* Objects are alike.
Symmetry == Permutations(Objs)

\* Safety. No task can reach freed memory.
NoDangling == \A o \in Close(globals \cup UNION {roots[h] : h \in Heaps}) : home[o] # "free"

\* A task holds pointers into its own heap, its ancestors' and pinned
\* objects only.
Disentangled ==
  \A t \in Running : \A o \in roots[t] : home[o] \in Anc(t) \/ o \in pinned

\* Everything a pinned object points to is pinned or in the root heap.
PinsClosed == \A o \in pinned : \A p \in fields[o] : p \in pinned \/ home[p] = "r"
=======================================================================
