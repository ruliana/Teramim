--------------------------- MODULE CodeTable ---------------------------
(***************************************************************************)
(* The function table (docs/architecture.md, sections 7.3 and 10.8):       *)
(* append-only, lock-free for readers, with concurrent loaders, readers    *)
(* and JIT tier-up.                                                        *)
(*                                                                         *)
(* A loader reserves a block of ids under the append lock, builds each     *)
(* function privately, and publishes it with a release store into its     *)
(* slot. Only then can a closure (or a top-level variable) carry its id to *)
(* other threads. Redefining a top-level procedure loads a new function    *)
(* under a fresh id; the old one stays installed, because a thread may    *)
(* still be running it. Tier-up compiles native code privately and        *)
(* publishes the entry pointer with a release store; readers either see   *)
(* no native code (and interpret) or complete native code.                 *)
(*                                                                         *)
(* Code mapping (rvm/src/code/mod.rs, rvm/src/jit):                        *)
(*   Reserve     CodeTable::reserve                                        *)
(*   Build/Install  CodeTable::install (Box, then slot store Release)      *)
(*   Share       a closure or top-level cell carrying the id               *)
(*   Read        code::get / get_in (slot load Acquire)                    *)
(*   Compile/PublishNative  jit::tier_up (native_body store Release)       *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets

CONSTANTS Loaders, Readers, MaxIds

VARIABLES
  len,       \* ids reserved so far (1..len)
  body,      \* [1..MaxIds -> {"none","building","built"}]: private body state
  slot,      \* [1..MaxIds -> BOOLEAN]: published pointer
  installs,  \* [1..MaxIds -> Nat]: times each id was installed
  shared,    \* ids reachable by other threads (closures, top-level cells)
  native,    \* [1..MaxIds -> {"none","compiling","ready"}]
  nptr,      \* [1..MaxIds -> BOOLEAN]: published native entry
  mine,      \* [Loaders -> SUBSET (1..MaxIds)]: ids a loader reserved
  seen       \* [Readers -> {"ok","partial","nocode","badnative"}]: worst observation

vars == <<len, body, slot, installs, shared, native, nptr, mine, seen>>

Ids == 1..MaxIds

Init ==
  /\ len = 0
  /\ body = [i \in Ids |-> "none"]
  /\ slot = [i \in Ids |-> FALSE]
  /\ installs = [i \in Ids |-> 0]
  /\ shared = {}
  /\ native = [i \in Ids |-> "none"]
  /\ nptr = [i \in Ids |-> FALSE]
  /\ mine = [l \in Loaders |-> {}]
  /\ seen = [r \in Readers |-> "ok"]

\* Reserve one id. One atomic step: the code holds the append lock for it
\* (a block of n ids is n of these steps).
Reserve(l) ==
  /\ len < MaxIds
  /\ len' = len + 1
  /\ mine' = [mine EXCEPT ![l] = @ \cup {len + 1}]
  /\ UNCHANGED <<body, slot, installs, shared, native, nptr, seen>>

Build(l, i) ==
  /\ i \in mine[l]
  /\ body[i] = "none"
  /\ body' = [body EXCEPT ![i] = "building"]
  /\ UNCHANGED <<len, slot, installs, shared, native, nptr, mine, seen>>

Built(l, i) ==
  /\ i \in mine[l]
  /\ body[i] = "building"
  /\ body' = [body EXCEPT ![i] = "built"]
  /\ UNCHANGED <<len, slot, installs, shared, native, nptr, mine, seen>>

\* Release store: only a completely built function is published.
Install(l, i) ==
  /\ i \in mine[l]
  /\ body[i] = "built"
  /\ ~slot[i]
  /\ slot' = [slot EXCEPT ![i] = TRUE]
  /\ installs' = [installs EXCEPT ![i] = @ + 1]
  /\ UNCHANGED <<len, body, shared, native, nptr, mine, seen>>

\* The loader makes a closure (or defines a top-level) with the id.
Share(l, i) ==
  /\ i \in mine[l]
  /\ slot[i]
  /\ shared' = shared \cup {i}
  /\ UNCHANGED <<len, body, slot, installs, native, nptr, mine, seen>>

\* A reader calls a function it reached through a shared reference.
Read(r, i) ==
  /\ i \in shared
  /\ seen' = [seen EXCEPT ![r] =
       IF ~slot[i] THEN "nocode"
       ELSE IF body[i] # "built" THEN "partial"
       ELSE IF nptr[i] /\ native[i] # "ready" THEN "badnative"
       ELSE @]
  /\ UNCHANGED <<len, body, slot, installs, shared, native, nptr, mine>>

\* Tier-up by whichever thread crossed the threshold.
Compile(i) ==
  /\ i \in shared
  /\ native[i] = "none"
  /\ native' = [native EXCEPT ![i] = "compiling"]
  /\ UNCHANGED <<len, body, slot, installs, shared, nptr, mine, seen>>

Compiled(i) ==
  /\ native[i] = "compiling"
  /\ native' = [native EXCEPT ![i] = "ready"]
  /\ UNCHANGED <<len, body, slot, installs, shared, nptr, mine, seen>>

PublishNative(i) ==
  /\ native[i] = "ready"
  /\ ~nptr[i]
  /\ nptr' = [nptr EXCEPT ![i] = TRUE]
  /\ UNCHANGED <<len, body, slot, installs, shared, native, mine, seen>>

Next ==
  \/ \E l \in Loaders : Reserve(l)
  \/ \E l \in Loaders, i \in Ids : Build(l, i) \/ Built(l, i) \/ Install(l, i) \/ Share(l, i)
  \/ \E r \in Readers, i \in Ids : Read(r, i)
  \/ \E i \in Ids : Compile(i) \/ Compiled(i) \/ PublishNative(i)

Spec == Init /\ [][Next]_vars

----------------------------------------------------------------------------
TypeOK ==
  /\ len \in 0..MaxIds
  /\ body \in [Ids -> {"none", "building", "built"}]
  /\ slot \in [Ids -> BOOLEAN]
  /\ shared \subseteq Ids
  /\ seen \in [Readers -> {"ok", "partial", "nocode", "badnative"}]

\* A reader never sees a partly installed function or partial native code,
\* and never finds an empty slot behind a shared id.
NoPartialFunction == \A r \in Readers : seen[r] = "ok"

\* Ids are never reused: each id is reserved by one loader and installed
\* at most once.
IdsNeverReused ==
  /\ \A i \in Ids : installs[i] <= 1
  /\ \A l, m \in Loaders : l # m => mine[l] \cap mine[m] = {}
=============================================================================
