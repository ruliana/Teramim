# Per program, min over reps for each of 8 layouts; prints the mean and best over layouts.
import subprocess,os,math,sys,resource
W=os.getcwd()+'/bench/'
progs=[W+p for p in sys.argv[2:]]; N=int(sys.argv[1]); tot=[]
def run(v,p,pad):
    env=dict(os.environ,RVM_CACHE='/tmp/cache-p'+v,LANG='C.UTF-8',XPAD=str(pad))
    t=resource.getrusage(resource.RUSAGE_CHILDREN)
    subprocess.run(['/tmp/img/p%s/bin/tera'%v,p],env=env,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,check=True,cwd=os.path.dirname(p))
    u=resource.getrusage(resource.RUSAGE_CHILDREN); return u.ru_utime-t.ru_utime+u.ru_stime-t.ru_stime
for p in progs:
    for v in('base','rust'): run(v,p,0)
    b={}
    for i in range(N):
        for pad in range(0,64,8):
            for v in (('base','rust') if i%2 else ('rust','base')):
                b[v,pad]=min(b.get((v,pad),9e9),run(v,p,pad))
    B=[b['base',q] for q in range(0,64,8)]; R=[b['rust',q] for q in range(0,64,8)]
    r=sum(R)/sum(B); tot.append(math.log(r))
    print('%-16s mean %.3f best %.3f  C %s  Rust %s'%(os.path.basename(p),r,min(R)/min(B),' '.join('%.3f'%x for x in B),' '.join('%.3f'%x for x in R)),flush=True)
print('geomean of means %.3f'%math.exp(sum(tot)/len(tot)))
