;;; (system vm vm) for Teramim.
;;;
;;; The interface of Guile 3.0.12's module of this name (module/system/
;;; vm/vm.scm, LGPL).  Guile's defines `call-with-stack-overflow-handler'
;;; and `call-with-heap-allocation-limit' over C helpers that open a
;;; dynwind in one call and close it in another; here both come whole
;;; from the extension (runtime/kernel.scm, "scm_init_vm").

(define-module (system vm vm)
  #:export (call-with-vm
            call-with-stack-overflow-handler
            call-with-heap-allocation-limit
            vm-trace-level set-vm-trace-level!
            vm-engine set-vm-engine! set-default-vm-engine!
            vm-add-apply-hook! vm-add-return-hook!
            vm-add-next-hook! vm-add-abort-hook!
            vm-remove-apply-hook! vm-remove-return-hook!
            vm-remove-next-hook! vm-remove-abort-hook!))

(eval-when (expand load eval)
  (load-extension (string-append "libguile-" (effective-version))
                  "scm_init_vm"))
