--------------------------- MODULE Residency ---------------------------
(***************************************************************************)
(* Host/device residency of one typed buffer (docs/architecture.md,       *)
(* section 6 item 2; M3.3).                                                *)
(*                                                                         *)
(* A buffer may have a valid copy on the host, on the device, or both.     *)
(* Every completed write makes a new version; only the copy written to     *)
(* stays valid. Scheme reads and writes the host copy; a kernel reads and  *)
(* writes the device copy. Before Scheme touches a buffer whose host copy  *)
(* is stale, the VM copies it back ("sync"), after waiting for kernels on  *)
(* that buffer to finish; uploads go the other way before a kernel starts. *)
(*                                                                         *)
(* Code mapping (rvm/src/runtime/bytevectors.rs):                          *)
(*   res, version   payload word 3 (residency bits, version above them)    *)
(*   HostRead/Write `host_ptr` (fast path: host bit set)                   *)
(*   StartSync...   `host_ptr` slow path -> the device plugin's download   *)
(*   Kernel*        the device plugin (extension project; none yet, so on  *)
(*                  the core every buffer stays host-only)                 *)
(***************************************************************************)
EXTENDS Naturals

CONSTANTS Threads, MaxVersion

VARIABLES
  latest,   \* version of the last completed write
  hostVer,  \* version held by the host copy
  devVer,   \* version held by the device copy
  res,      \* subset of {"host", "device"}: copies that are valid
  kernel,   \* "idle" | "reading" | "writing": a kernel in flight on the buffer
  sync,     \* "none" | "down" | "up": a copy in flight
  seen      \* [Threads -> Nat]: version each thread last read on the host

vars == <<latest, hostVer, devVer, res, kernel, sync, seen>>

TypeOK ==
  /\ latest \in 0..MaxVersion
  /\ hostVer \in 0..MaxVersion /\ devVer \in 0..MaxVersion
  /\ res \subseteq {"host", "device"}
  /\ kernel \in {"idle", "reading", "writing"}
  /\ sync \in {"none", "down", "up"}
  /\ seen \in [Threads -> 0..MaxVersion]

Init ==
  /\ latest = 0 /\ hostVer = 0 /\ devVer = 0
  /\ res = {"host"}
  /\ kernel = "idle" /\ sync = "none"
  /\ seen = [t \in Threads |-> 0]

\* Scheme reads the host copy (only when it is valid: otherwise it waits
\* for a sync).
HostRead(t) ==
  /\ "host" \in res
  /\ sync = "none"
  /\ seen' = [seen EXCEPT ![t] = hostVer]
  /\ UNCHANGED <<latest, hostVer, devVer, res, kernel, sync>>

\* Scheme writes the host copy: a new version, the device copy goes stale.
HostWrite(t) ==
  /\ "host" \in res
  /\ sync = "none"
  /\ kernel = "idle"
  /\ latest < MaxVersion
  /\ latest' = latest + 1
  /\ hostVer' = latest + 1
  /\ res' = {"host"}
  /\ UNCHANGED <<devVer, kernel, sync, seen>>

\* The host copy is stale: wait for kernels, then download.
StartDownload ==
  /\ "host" \notin res
  /\ kernel = "idle"
  /\ sync = "none"
  /\ sync' = "down"
  /\ UNCHANGED <<latest, hostVer, devVer, res, kernel, seen>>

FinishDownload ==
  /\ sync = "down"
  /\ hostVer' = devVer
  /\ res' = res \cup {"host"}
  /\ sync' = "none"
  /\ UNCHANGED <<latest, devVer, kernel, seen>>

\* A kernel needs the device copy: upload it first.
StartUpload ==
  /\ "device" \notin res
  /\ kernel = "idle"
  /\ sync = "none"
  /\ sync' = "up"
  /\ UNCHANGED <<latest, hostVer, devVer, res, kernel, seen>>

FinishUpload ==
  /\ sync = "up"
  /\ devVer' = hostVer
  /\ res' = res \cup {"device"}
  /\ sync' = "none"
  /\ UNCHANGED <<latest, hostVer, kernel, seen>>

KernelStart(mode) ==
  /\ "device" \in res
  /\ kernel = "idle"
  /\ sync = "none"
  /\ kernel' = mode
  /\ UNCHANGED <<latest, hostVer, devVer, res, sync, seen>>

\* A writing kernel completes a new version on the device.
KernelEnd ==
  /\ kernel # "idle"
  /\ IF kernel = "writing" /\ latest < MaxVersion
       THEN /\ latest' = latest + 1
            /\ devVer' = latest + 1
            /\ res' = {"device"}
       ELSE UNCHANGED <<latest, devVer, res>>
  /\ kernel' = "idle"
  /\ UNCHANGED <<hostVer, sync, seen>>

Next ==
  \/ \E t \in Threads : HostRead(t) \/ HostWrite(t)
  \/ StartDownload \/ FinishDownload \/ StartUpload \/ FinishUpload
  \/ KernelStart("reading") \/ KernelStart("writing") \/ KernelEnd

Fairness ==
  /\ WF_vars(FinishDownload) /\ WF_vars(FinishUpload) /\ WF_vars(KernelEnd)
  /\ WF_vars(StartDownload)

Spec == Init /\ [][Next]_vars /\ Fairness

---------------------------------------------------------------------------
\* Every valid copy holds the last completed write.
ValidCopiesCurrent ==
  /\ ("host" \in res) => hostVer = latest
  /\ ("device" \in res) => devVer = latest

\* Some copy is always valid.
SomeCopyValid == res # {}

\* No read returns data older than the last completed write: a read
\* happens only on a valid host copy, which is current (checked on the
\* step that performs the read).
NoStaleRead == [][\A t \in Threads : seen'[t] # seen[t] => seen'[t] = latest]_vars

\* A pending sync completes.
SyncCompletes == (sync # "none") ~> (sync = "none")

\* Scheme gets a valid host copy back once kernels stop.
HostEventuallyValid == ("host" \notin res /\ kernel = "idle") ~> ("host" \in res \/ kernel # "idle")
=============================================================================
