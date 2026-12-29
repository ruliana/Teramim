#!/bin/bash
# Whom does the service read: a copy of Python outside its package, node, Guile with its JIT, a program in a container?
T=/tmp/tera/bin/tera
export RVM_CACHE=/tmp/cache; $T -c 1
cp "$(readlink -f "$(command -v python3)")" /tmp/python-copy
cat > /tmp/loop.scm <<'X'
(define (loop i n) (if (< i n) (loop (+ i 1) n) i))
(let ((end (+ (current-time) 4))) (let lp () (loop 0 1000000) (if (< (current-time) end) (lp))))
X
echo "== outside"
python3 .github/tmp/where.py "$T -c (sleep 3)" "guile /tmp/loop.scm" "node -e setTimeout(()=>1,3000)" "/tmp/python-copy -c __import__('time').sleep(3)"
echo "== in a container of its own"
docker run --rm -v /tmp:/tmp -v "$PWD:$PWD" -w "$PWD" -e RVM_CACHE ubuntu:24.04 bash -c "(apt-get update; apt-get install -y python3 libunistring5) >/dev/null 2>&1; python3 .github/tmp/where.py '$T -c (sleep 3)'"
echo "== in a container with the files of the machine"
docker run --rm -v /:/host -e RVM_CACHE -e PATH ubuntu:24.04 chroot /host bash -c "cd $PWD; python3 .github/tmp/where.py '$T -c (sleep 3)'"
echo "== what the programs of the benchmark need, outside and in the container"
for i in 1 2 3; do /usr/bin/time -f "outside %M KB" $T /tmp/loop.scm; done
docker run --rm -v /:/host -e RVM_CACHE -e PATH ubuntu:24.04 chroot /host bash -c "for i in 1 2 3; do /usr/bin/time -f 'container %M KB' $T /tmp/loop.scm; done"
