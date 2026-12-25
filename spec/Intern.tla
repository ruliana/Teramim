---------------------------- MODULE Intern ----------------------------
(***************************************************************************)
(* Concurrent symbol interning (docs/architecture.md, sections 7.3, 10.8). *)
(*                                                                         *)
(* The symbol table is an open-addressed array of slots. Readers probe it  *)
(* without a lock, one acquire load per slot. A miss takes the insert      *)
(* lock, probes again from the start (another thread may have inserted the *)
(* name meanwhile), allocates the symbol, fills it in, and only then       *)
(* publishes it into an empty slot with a release store. Growth copies the *)
(* slots into a new array under the same lock and publishes the new array  *)
(* last; readers that still hold the old array see a prefix of the same   *)
(* contents, which is why growth is not modeled separately: the old array  *)
(* never loses a symbol and a reader that misses falls into the locked     *)
(* path, which reads the current array.                                    *)
(*                                                                         *)
(* A collection stops every thread between two operations and takes the    *)
(* symbols nothing holds out of the table; a later intern of the name      *)
(* makes a new symbol. Slots after the gap move into it, so that a probe   *)
(* still stops at the first empty slot. (A thread that is not stopped      *)
(* takes the lock for its whole probe: it is a thread that starts at       *)
(* "lock".)                                                                *)
(*                                                                         *)
(* Code mapping (rvm/src/object/mod.rs):                                   *)
(*   ReadProbe          probe: lock-free loop                              *)
(*   Lock/LockedProbe   add_symbol: lock, re-probe                         *)
(*   Alloc/Publish      add_symbol: build_symbol, then slot store          *)
(*   Collect            sweep_symbols, remove_symbol                       *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets

CONSTANTS Threads, Names, NSlots, MaxSyms

VARIABLES
  slot,     \* [1..NSlots -> {0} \cup Syms]: published symbol per slot (0 empty)
  sym,      \* [Syms -> Names \cup {"?"}]: name stored in an allocated symbol
  nsyms,    \* symbols allocated so far (ids 1..nsyms)
  lock,     \* holder of the insert lock, or "none"
  pc,       \* [Threads -> {"idle","read","lock","locked","alloc","done"}]
  want,     \* [Threads -> Names]: the name being interned
  i,        \* [Threads -> 1..NSlots+1]: probe position
  cand,     \* [Threads -> Nat]: symbol allocated but not yet published
  result    \* [Threads -> Nat]: symbol returned (0 = none yet)

vars == <<slot, sym, nsyms, lock, pc, want, i, cand, result>>

Syms == 1..MaxSyms

TypeOK ==
  /\ slot \in [1..NSlots -> 0..MaxSyms]
  /\ nsyms \in 0..MaxSyms
  /\ lock \in Threads \cup {"none"}
  /\ pc \in [Threads -> {"idle", "read", "lock", "locked", "alloc", "done"}]
  /\ want \in [Threads -> Names]
  /\ i \in [Threads -> 1..NSlots + 1]
  /\ cand \in [Threads -> 0..MaxSyms]
  /\ result \in [Threads -> 0..MaxSyms]

Init ==
  /\ slot = [s \in 1..NSlots |-> 0]
  /\ sym = [s \in Syms |-> "?"]
  /\ nsyms = 0
  /\ lock = "none"
  /\ pc = [t \in Threads |-> "idle"]
  /\ want \in [Threads -> Names]
  /\ i = [t \in Threads |-> 1]
  /\ cand = [t \in Threads |-> 0]
  /\ result = [t \in Threads |-> 0]

\* A thread starts interning `want[t]` (each thread interns once; the
\* initial state picks every combination of names).
Start(t) ==
  /\ pc[t] = "idle"
  /\ pc' = [pc EXCEPT ![t] = "read"]
  /\ i' = [i EXCEPT ![t] = 1]
  /\ UNCHANGED <<slot, sym, nsyms, lock, want, cand, result>>

\* Lock-free probe: one acquire load of a slot. A published slot always
\* holds a fully initialized symbol, so reading its name is safe.
ReadProbe(t) ==
  /\ pc[t] = "read"
  /\ IF i[t] > NSlots \/ slot[i[t]] = 0
       THEN /\ pc' = [pc EXCEPT ![t] = "lock"]          \* miss
            /\ UNCHANGED <<i, result>>
       ELSE IF sym[slot[i[t]]] = want[t]
         THEN /\ result' = [result EXCEPT ![t] = slot[i[t]]]
              /\ pc' = [pc EXCEPT ![t] = "done"]
              /\ UNCHANGED i
         ELSE /\ i' = [i EXCEPT ![t] = i[t] + 1]
              /\ UNCHANGED <<pc, result>>
  /\ UNCHANGED <<slot, sym, nsyms, lock, want, cand>>

Lock(t) ==
  /\ pc[t] = "lock"
  /\ lock = "none"
  /\ lock' = t
  /\ pc' = [pc EXCEPT ![t] = "locked"]
  /\ i' = [i EXCEPT ![t] = 1]
  /\ UNCHANGED <<slot, sym, nsyms, want, cand, result>>

\* Probe again under the lock.
LockedProbe(t) ==
  /\ pc[t] = "locked"
  /\ IF i[t] <= NSlots /\ slot[i[t]] # 0 /\ sym[slot[i[t]]] = want[t]
       THEN /\ result' = [result EXCEPT ![t] = slot[i[t]]]
            /\ lock' = "none"
            /\ pc' = [pc EXCEPT ![t] = "done"]
            /\ UNCHANGED i
       ELSE IF i[t] <= NSlots /\ slot[i[t]] # 0
         THEN /\ i' = [i EXCEPT ![t] = i[t] + 1]
              /\ UNCHANGED <<pc, result, lock>>
         ELSE /\ pc' = [pc EXCEPT ![t] = "alloc"]          \* empty slot i[t]
              /\ UNCHANGED <<i, result, lock>>
  /\ UNCHANGED <<slot, sym, nsyms, want, cand>>

\* Allocate and initialize the symbol (not yet visible to readers).
Alloc(t) ==
  /\ pc[t] = "alloc"
  /\ cand[t] = 0
  /\ nsyms < MaxSyms
  /\ nsyms' = nsyms + 1
  /\ sym' = [sym EXCEPT ![nsyms + 1] = want[t]]
  /\ cand' = [cand EXCEPT ![t] = nsyms + 1]
  /\ UNCHANGED <<slot, lock, pc, want, i, result>>

\* Release store of the symbol into the empty slot found under the lock.
Publish(t) ==
  /\ pc[t] = "alloc"
  /\ cand[t] # 0
  /\ slot' = [slot EXCEPT ![i[t]] = cand[t]]
  /\ result' = [result EXCEPT ![t] = cand[t]]
  /\ cand' = [cand EXCEPT ![t] = 0]
  /\ lock' = "none"
  /\ pc' = [pc EXCEPT ![t] = "done"]
  /\ UNCHANGED <<sym, nsyms, want, i>>

\* A thread lets go of its symbol and may intern another name.
Drop(t) ==
  /\ pc[t] = "done"
  /\ pc' = [pc EXCEPT ![t] = "idle"]
  /\ result' = [result EXCEPT ![t] = 0]
  /\ \E n \in Names : want' = [want EXCEPT ![t] = n]
  /\ UNCHANGED <<slot, sym, nsyms, lock, i, cand>>

Held == {result[t] : t \in Threads}
Live == {s \in 1..NSlots : slot[s] \in Held \ {0}}

\* Every thread is between two operations. The live symbols stay, in the
\* same order, without gaps (every name here has the same hash: the probe
\* starts at slot 1).
Collect ==
  /\ \A t \in Threads : pc[t] \in {"idle", "done"}
  /\ slot' = [s \in 1..NSlots |->
       IF \E l \in Live : Cardinality({m \in Live : m <= l}) = s
         THEN slot[CHOOSE l \in Live : Cardinality({m \in Live : m <= l}) = s]
         ELSE 0]
  /\ UNCHANGED <<sym, nsyms, lock, pc, want, i, cand, result>>

Next == Collect \/ \E t \in Threads :
  Start(t) \/ ReadProbe(t) \/ Lock(t) \/ LockedProbe(t) \/ Alloc(t) \/ Publish(t) \/ Drop(t)

Spec == Init /\ [][Next]_vars /\ \A t \in Threads : WF_vars(
  Start(t) \/ ReadProbe(t) \/ Lock(t) \/ LockedProbe(t) \/ Alloc(t) \/ Publish(t))

----------------------------------------------------------------------------
\* Safety: one symbol per name at a time. Every returned symbol carries the
\* name asked for, and two threads that asked for the same name got the
\* same symbol.
OneSymbolPerName ==
  /\ \A t \in Threads : result[t] # 0 => sym[result[t]] = want[t]
  /\ \A t, u \in Threads :
       (result[t] # 0 /\ result[u] # 0 /\ want[t] = want[u]) => result[t] = result[u]
  /\ \A a, b \in 1..NSlots :
       (slot[a] # 0 /\ slot[b] # 0 /\ a # b) => sym[slot[a]] # sym[slot[b]]

\* Readers never see a half-built symbol: published slots hold named symbols.
PublishedComplete == \A s \in 1..NSlots : slot[s] # 0 => sym[slot[s]] # "?"

\* Liveness: every intern returns (while there are symbols to allocate).
EveryInternReturns ==
  \A t \in Threads : (pc[t] = "read") ~> (pc[t] = "done" \/ nsyms = MaxSyms)
=============================================================================
