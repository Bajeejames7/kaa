import numpy as np, sys, os
from PIL import Image, ImageFilter
W,H = 2560,1440
out = sys.argv[1]
yy, xx = np.mgrid[0:H,0:W].astype(np.float32); u, v = xx/W, yy/H
def hexc(h): return np.array([int(h[i:i+2],16) for i in (0,2,4)],np.float32)/255
def smooth(e0,e1,x):
    t=np.clip((x-e0)/(e1-e0),0,1); return t*t*(3-2*t)
def grad(stops,t):
    t=np.clip(t,0,1); img=np.zeros(t.shape+(3,),np.float32)
    for (p0,c0),(p1,c1) in zip(stops,stops[1:]):
        m=(t>=p0)&(t<=p1); k=((t-p0)/max(p1-p0,1e-6))[m]; img[m]=hexc(c0)+(hexc(c1)-hexc(c0))*k[:,None]
    return img
def save(img,name,seed):
    rng=np.random.default_rng(seed); img=img+(rng.random(img.shape,dtype=np.float32)-0.5)/255*2.2
    Image.fromarray((np.clip(img,0,1)*255+0.5).astype(np.uint8)).save(os.path.join(out,name),quality=94)

def hills(name, sky, sun, glow, hill_cols, rim, seed, sunx=0.68, suny=0.55):
    rng=np.random.default_rng(seed); img=grad(sky, v*1.05)
    d=np.sqrt(((u-sunx)*1.78)**2+(v-suny)**2); img+=hexc(glow)*np.exp(-(d/0.16)**2)[...,None]*sun
    n=len(hill_cols)
    for i,(ct,cb) in enumerate(hill_cols):
        base=0.56+i*(0.38/n); amp=0.028+0.005*i; f=rng.uniform(1.4,2.8); ph=rng.uniform(0,6.3)
        crest=base+amp*np.sin(u*np.pi*f+ph)+amp*0.45*np.sin(u*np.pi*f*2.7+ph*1.9)+amp*0.2*np.sin(u*np.pi*f*6.1+ph)
        inside=smooth(crest-0.0015,crest+0.0015,v); depth=np.clip((v-crest)/0.25,0,1)
        col=hexc(ct)+(hexc(cb)-hexc(ct))*depth[...,None]
        col=col+(np.exp(-((v-crest)/0.004)**2)*0.16)[...,None]*hexc(rim)
        img=img*(1-inside[...,None])+col*inside[...,None]
    save(img,name,seed)

def field(name, bg, blobs, seed):
    img=grad(bg, v)
    for cx,cy,r,c,a in blobs:
        d=np.sqrt(((u-cx)*1.78)**2+(v-cy)**2); img+=hexc(c)*(np.exp(-(d/r)**2)*a)[...,None]*0.55
    img=img/(1+img*0.35)
    img=np.asarray(Image.fromarray((np.clip(img,0,1)*255).astype(np.uint8)).filter(ImageFilter.GaussianBlur(18)),np.float32)/255
    save(img,name,seed)

def waves(name, bg, bands, seed):
    # Sonoma-style sweeping translucent ribbons
    img=grad(bg, v); rng=np.random.default_rng(seed)
    for c,a in bands:
        f=rng.uniform(0.8,1.6); ph=rng.uniform(0,6.3); y0=rng.uniform(0.3,0.75); th=rng.uniform(0.08,0.18)
        center=y0+0.12*np.sin(u*np.pi*f+ph)+0.05*np.sin(u*np.pi*f*2.3+ph*1.3)
        band=np.exp(-((v-center)/th)**2)
        img=img*(1-band[...,None]*a)+hexc(c)*(band*a)[...,None]
    save(img,name,seed)

hills('kaa-tahoe-dawn.jpg',[(0,'1b2a55'),(0.4,'4c5aa0'),(0.65,'e7a3b5'),(0.85,'fbd3b0'),(1,'fde7c8')],0.45,'fff1d6',
      [('9a86c8','6b5ea8'),('7b6bb4','554a93'),('5d5199','3f3677'),('41397a','2b2559'),('2a2552','1a1638')],'fff0e0',11,0.32,0.6)
hills('kaa-sierra-night.jpg',[(0,'02040c'),(0.4,'0a1433'),(0.7,'1c2d5e'),(1,'2d4374')],0.25,'7fa8ff',
      [('1b2a52','111c3d'),('14213f','0c152e'),('0e1830','081022'),('091022','050a17'),('05080f','020409')],'9fc0ff',23,0.25,0.5)
hills('kaa-emerald-hills.jpg',[(0,'062226'),(0.4,'0f4a4f'),(0.68,'4fa38f'),(0.85,'b9e0b5'),(1,'e8f4cf')],0.3,'f3ffd9',
      [('2f8f6e','1f6b55'),('237559','185443'),('185c46','0f4033'),('0f4636','0a2f27'),('08301f','041c13')],'eaffd8',37,0.75,0.58)
hills('kaa-tahoe-dusk.jpg',[(0,'0b1026'),(0.35,'2a1f5c'),(0.62,'b4507a'),(0.8,'f29a76'),(1,'f7c59f')],0.35,'ffb38a',
      [('7a3b78','4a2463'),('5a2a6e','331a55'),('3b1f5e','211444'),('24164a','140d30'),('140d32','0a0720')],'ffc2a0',7)
field('kaa-liquid-field.jpg',[(0,'0a0d1f'),(1,'05060f')],[(0.25,0.35,0.42,'5b3df5',0.95),(0.7,0.3,0.38,'e04f8f',0.85),(0.55,0.75,0.45,'1fa2ff',0.8),(0.9,0.8,0.3,'ff8a3d',0.6),(0.1,0.85,0.3,'2ee6c5',0.45)],5)
field('kaa-aurora-field.jpg',[(0,'03101a'),(1,'020a10')],[(0.2,0.3,0.4,'19d3a2',0.9),(0.55,0.25,0.35,'3a7bff',0.8),(0.8,0.45,0.4,'8f4dff',0.75),(0.4,0.8,0.35,'0fb5c9',0.5)],9)
waves('kaa-sonoma-waves.jpg',[(0,'101531'),(1,'1d1240')],[('ff6fa8',0.55),('7b6cff',0.6),('ffb36b',0.45),('46c6ff',0.4)],13)
waves('kaa-ocean-waves.jpg',[(0,'04122a'),(1,'061a33')],[('1f8fff',0.6),('21d4c6',0.5),('7a5cff',0.45),('0b5ed7',0.55)],17)
print('ok')
