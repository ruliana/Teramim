"""Input files of the typical programs (set C): gen.py DIR.  The same
bytes every time (the .expected files depend on them)."""
import json
import os
import random
import sys
R = random.Random(7)
D = sys.argv[1] + '/'
os.makedirs(D, exist_ok=True)
paths=['/','/index.html','/api/items','/api/users','/login','/static/app.js','/static/site.css']+['/item/%d'%i for i in range(300)]
ua=['Mozilla/5.0 (X11; Linux x86_64)','curl/8.5.0','Googlebot/2.1']
with open(D+'access.log','w') as f:
    for i in range(300000):
        f.write('%d.%d.%d.%d - - [%02d/Dec/2026:%02d:%02d:%02d +0000] "%s %s HTTP/1.1" %d %d "-" "%s"\n'%(R.randrange(1,255),R.randrange(255),R.randrange(255),R.randrange(255),R.randrange(1,29),R.randrange(24),R.randrange(60),R.randrange(60),R.choice(['GET','GET','GET','POST']),R.choice(paths),R.choice([200,200,200,200,304,404,500]),R.randrange(100,90000),R.choice(ua)))
with open(D+'small.csv','w') as f:
    f.write('name,qty,price\n')
    for i in range(500): f.write('part%d,%d,%.2f\n'%(i%40,R.randrange(1,50),R.random()*100))
with open(D+'orders.csv','w') as f:
    f.write('id,customer,sku,qty,price,date\n')
    for i in range(300000): f.write('%d,c%d,s%d,%d,%d,2026-%02d-%02d\n'%(i,R.randrange(5000),R.randrange(800),R.randrange(1,20),R.randrange(100,99999),R.randrange(1,13),R.randrange(1,29)))
with open(D+'customers.csv','w') as f:
    f.write('id,name,region\n')
    for i in range(5000): f.write('c%d,Customer %d,%s\n'%(i,i,R.choice(['north','south','east','west'])))
with open(D+'events.jsonl','w') as f:
    for i in range(60000):
        f.write(json.dumps({'id':i,'user':'user%d'%R.randrange(3000),'type':R.choice(['click','view','buy','error']),'ms':R.randrange(5000),'ok':R.random()<.9,'tags':[R.choice('abcdef') for _ in range(3)],'geo':{'country':R.choice(['BR','US','DE','JP']),'lat':round(R.random()*90,4)}},separators=(',',':'))+'\n')
w=[''.join(R.choice('abcdefghijklmnopqrstuvwxyz') for _ in range(R.randrange(2,10))) for _ in range(20000)]
with open(D+'words.txt','w') as f:
    for i in range(80000): f.write(' '.join(R.choice(w).capitalize() if R.random()<.1 else R.choice(w) for _ in range(12))+'.\n')
for d in range(200):
    p=D+'tree/d%d/s%d'%(d%20,d); os.makedirs(p,exist_ok=True)
    for k in range(60): open(p+'/f%d.%s'%(k,R.choice(['txt','scm','c','md','log'])),'w').write('x'*R.randrange(4000))
