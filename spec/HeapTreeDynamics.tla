------------------------ MODULE HeapTreeDynamics ------------------------
(***************************************************************************)
(* How the heap tree changes shape (rvm/src/heap/tree.rs): HeapTree.tla    *)
(* checks what a local collection may free in a fixed fork-join tree; this *)
(* spec checks that the tree itself stays well formed while tasks fork,    *)
(* are stolen, finish merge by merge, collapse, and abandon forks.         *)
(*                                                                         *)
(* A heap has a parent, a count of children (unmerged child heaps plus     *)
(* reservations: promoted forks whose heap does not exist yet), and, once  *)
(* merged, the heap it was merged into (uf). Each thread runs a stack of   *)
(* tasks: the top one runs, the others are suspended under it; the bottom *)
(* one is the thread's root task, on a root heap of its own. A task       *)
(* allocates in its current heap (cur) and owns the heaps from cur up to   *)
(* its base heap.                                                          *)
(*                                                                         *)
(* Code mapping:                                                           *)
(*   Promote    task_promote: split (the task continues in a new child)    *)
(*              and a reservation for the fork's heap                      *)
(*   Unpromote  task_unpromote: the maker runs the fork itself             *)
(*   Begin      task_begin: a thread runs a promoted fork in a new child   *)
(*              of the heap that holds the fork; the reservation becomes   *)
(*              that child                                                 *)
(*   EndBody    the task's code returned or threw: it may leave forks      *)
(*              unjoined (abandoned) and starts finish_task                *)
(*   FinishStep one merge of finish_task (other threads run in between:    *)
(*              race_point); the merge of the base heap marks the fork     *)
(*              done in the same step (task_end's `done`, run in `merge`)  *)
(*   Join       the maker sees its fork done                               *)
(*   Collapse   one fold of collapse; enabled at any time, which covers    *)
(*              every call site (after a join, unpromote, ...)             *)
(*                                                                         *)
(* Guard = TRUE: collapse folds only into a heap the task owns (the rule  *)
(* of PR 67, said by ownership since S4: a heap records its owning task).  *)
(* With Guard = FALSE, TLC finds the P15 corruption: an abandoned          *)
(* fork's thief folds its base into the heap of the task that made the     *)
(* fork while that task is between two merges, and two tasks allocate in   *)
(* one heap.                                                               *)
(***************************************************************************)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS NThreads,  \* OS threads; thread t starts with a root task on heap t
          Forks,     \* fork identities (each forks at most once)
          Guard      \* TRUE: collapse stops at the task's base heap

\* Thread 1 is the main thread (heap 1, the root heap). The others are
\* raw threads or fiber/worker threads: each has a root heap of its own
\* (a global heap, depth 0 in tree.rs: bind_mutator after detach_next_thread),
\* whose root task may make forks too.
Threads == 1..NThreads
MaxHeaps == NThreads + 2 * Cardinality(Forks)
Heaps == 1..MaxHeaps
None == 0

VARIABLES parent,    \* [Heaps -> Heaps \cup {None}]
          children,  \* [Heaps -> Nat]
          uf,        \* [Heaps -> Heaps \cup {None}]: merged into
          nheaps,    \* heaps 1..nheaps exist
          stk,       \* [Threads -> Seq(task)]; task = [cur, base, fork, st]
          fst,       \* [Forks -> state of the fork]
          fp,        \* [Forks -> heap that holds the fork object]
          maker,     \* [Forks -> <<thread, depth in its stack>>]
          owner      \* [Heaps -> Heaps]: the owning task, named by its base

vars == <<parent, children, uf, nheaps, stk, fst, fp, maker, owner>>

RECURSIVE Find(_)
Find(h) == IF uf[h] = None THEN h ELSE Find(uf[h])

Live == {h \in 1..nheaps : uf[h] = None}

Top(t) == stk[t][Len(stk[t])]
Running(t) == Len(stk[t]) > 0 /\ Top(t).st = "run"
SetTop(t, task) == [stk EXCEPT ![t] = [@ EXCEPT ![Len(@)] = task]]

FStates == {"none", "promoted", "inline", "running", "done", "joined"}

TypeOK ==
  /\ nheaps \in Heaps
  /\ parent \in [Heaps -> Heaps \cup {None}]
  /\ children \in [Heaps -> Nat]
  /\ uf \in [Heaps -> Heaps \cup {None}]
  /\ fst \in [Forks -> FStates]

Init ==
  /\ parent = [h \in Heaps |-> None]
  /\ children = [h \in Heaps |-> 0]
  /\ uf = [h \in Heaps |-> None]
  /\ nheaps = NThreads
  /\ stk = [t \in Threads |-> <<[cur |-> t, base |-> t, fork |-> None, st |-> "run"]>>]
  /\ fst = [f \in Forks |-> "none"]
  /\ fp = [f \in Forks |-> None]
  /\ maker = [f \in Forks |-> <<1, 0>>]
  /\ owner = [h \in Heaps |-> h]

\* merge(c): c's blocks, pins and children go to its parent.
MergeVars(c) ==
  LET p == Find(parent[c]) IN
  /\ children' = [children EXCEPT ![p] = @ + children[c] - 1]
  /\ uf' = [uf EXCEPT ![c] = p]

\* split + the reservation: the fork object lives in the task's current
\* heap h, which gets the task's continuation heap and the fork's heap.
Promote(t, f) ==
  /\ Running(t)
  /\ fst[f] = "none"
  /\ nheaps < MaxHeaps
  /\ LET h == Find(Top(t).cur) c == nheaps + 1 IN
     /\ nheaps' = c
     /\ parent' = [parent EXCEPT ![c] = h]
     /\ children' = [children EXCEPT ![h] = @ + 2]
     /\ stk' = SetTop(t, [Top(t) EXCEPT !.cur = c])
     /\ fp' = [fp EXCEPT ![f] = h]
     /\ owner' = [owner EXCEPT ![c] = owner[h]]
  /\ fst' = [fst EXCEPT ![f] = "promoted"]
  /\ maker' = [maker EXCEPT ![f] = <<t, Len(stk[t])>>]
  /\ UNCHANGED uf

IsMaker(t, f) == maker[f] = <<t, Len(stk[t])>>

Unpromote(t, f) ==
  /\ Running(t)
  /\ IsMaker(t, f)
  /\ fst[f] = "promoted"
  /\ children' = [children EXCEPT ![Find(fp[f])] = @ - 1]
  /\ fst' = [fst EXCEPT ![f] = "inline"]
  /\ UNCHANGED <<parent, uf, nheaps, stk, fp, maker, owner>>

\* Another thread takes the fork: its own task (if any) is suspended.
Begin(w, f) ==
  /\ fst[f] = "promoted"
  /\ w # maker[f][1]
  /\ Running(w)
  /\ nheaps < MaxHeaps
  /\ LET h == nheaps + 1 IN
     /\ nheaps' = h
     /\ parent' = [parent EXCEPT ![h] = Find(fp[f])]
     /\ stk' = [stk EXCEPT ![w] = Append(@, [cur |-> h, base |-> h, fork |-> f, st |-> "run"])]
     /\ owner' = [owner EXCEPT ![h] = h]
  /\ fst' = [fst EXCEPT ![f] = "running"]
  /\ UNCHANGED <<children, uf, fp, maker>>

\* A fork task's code is over (returned or threw), joined forks or not.
EndBody(t) ==
  /\ Running(t)
  /\ Top(t).fork # None
  /\ stk' = SetTop(t, [Top(t) EXCEPT !.st = "fin"])
  /\ UNCHANGED <<parent, children, uf, nheaps, fst, fp, maker, owner>>

\* One merge of finish_task: from the current heap up to the base.
FinishStep(t) ==
  /\ Len(stk[t]) > 0
  /\ Top(t).st = "fin"
  /\ LET task == Top(t) h == Find(task.cur) IN
     /\ MergeVars(h)
     /\ IF h = task.base
          THEN /\ stk' = [stk EXCEPT ![t] = SubSeq(@, 1, Len(@) - 1)]
               /\ fst' = [fst EXCEPT ![task.fork] = "done"]
          ELSE /\ stk' = SetTop(t, [task EXCEPT !.cur = Find(parent[h])])
               /\ UNCHANGED fst
  /\ UNCHANGED <<parent, nheaps, fp, maker, owner>>

Join(t, f) ==
  /\ Running(t)
  /\ IsMaker(t, f)
  /\ fst[f] = "done"
  /\ fst' = [fst EXCEPT ![f] = "joined"]
  /\ UNCHANGED <<parent, children, uf, nheaps, stk, fp, maker, owner>>

\* One fold of collapse: the current heap is a leaf and its parent's only
\* child; the task continues in the parent.
Collapse(t) ==
  /\ Running(t)
  /\ LET task == Top(t) h == Find(task.cur) IN
     /\ parent[h] # None
     /\ Guard => owner[Find(parent[h])] = owner[h]
     /\ children[h] = 0
     /\ children[Find(parent[h])] = 1
     /\ MergeVars(h)
     /\ stk' = SetTop(t, [task EXCEPT !.cur = Find(parent[h])])
  /\ UNCHANGED <<parent, nheaps, fst, fp, maker, owner>>

Next ==
  \E t \in Threads :
     \/ EndBody(t) \/ FinishStep(t) \/ Collapse(t)
     \/ \E f \in Forks : Promote(t, f) \/ Unpromote(t, f) \/ Begin(t, f) \/ Join(t, f)

Spec == Init /\ [][Next]_vars

Tasks == UNION {{<<t, i>> : i \in 1..Len(stk[t])} : t \in Threads}
Task(x) == stk[x[1]][x[2]]

\* No two tasks allocate in (or own as current heap) the same heap.
OneTaskPerHeap ==
  \A x, y \in Tasks : x # y => Find(Task(x).cur) # Find(Task(y).cur)

\* A task runs only in heaps it owns (tree.rs `continue_in` asserts it).
OwnHeaps == \A x \in Tasks : owner[Find(Task(x).cur)] = Task(x).base

\* A task's current heap is a live heap.
CurLive == \A x \in Tasks : Find(Task(x).cur) \in Live

\* The child count of every live heap is its live child heaps plus the
\* reservations of promoted forks it holds (a leaf, collectable locally,
\* is exactly a heap with neither).
ChildrenExact ==
  \A h \in Live :
    children[h] =
      Cardinality({c \in Live : parent[c] # None /\ Find(parent[c]) = h})
      + Cardinality({f \in Forks : fst[f] = "promoted" /\ Find(fp[f]) = h})

\* Root heaps (the main one and the detached ones) are never merged.
RootsStay == \A t \in Threads : uf[t] = None /\ parent[t] = None
=======================================================================
