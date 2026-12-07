;; par-map of an allocating function: builds and sums lists (GC pressure).
(use-modules (ice-9 threads))
(define (work k)
  (let loop ((i 0) (acc 0))
    (if (= i 200) acc
        (loop (+ i 1) (+ acc (apply + (iota 1000 k)))))))
(display (apply + (par-map work (iota (* 256 (length (program-arguments))))))) (newline)
