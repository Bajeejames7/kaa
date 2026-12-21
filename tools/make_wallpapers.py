import numpy as np, sys, os
from PIL import Image, ImageFilter
W,H = 2560,1440
out = sys.argv[1]
yy, xx = np.mgrid[0:H,0:W].astype(np.float32)
u, v = xx/W, yy/H
rng = np.random.default_rng(7)

def lerp(a,b,t): return a+(b-a)*t[...,None]
def hexc(h): return np.array([int(h[i:i+2],16) for i in (0,2,4)],np.float32)/255
def smooth(e0,e1,x):
    t=np.clip((x-e0)/(e1-e0),0,1); return t*t*(3-2*t)
def grad(stops, t):
    t=np.clip(t,0,1); img=np.zeros(t.shape+(3,),np.float32)
    for (p0,c0),(p1,c1) in zip(stops,stops[1:]):
        m=(t>=p0)&(t<=p1); k=((t-p0)/max(p1-p0,1e-6))[m]
        img[m]=hexc(c0)+(hexc(c1)-hexc(c0))*k[:,None]
    return img
def finish(img, name):
    img = img + (rng.random(img.shape,dtype=np.float32)-0.5)/255*2.2   # dither: no banding
    Image.fromarray((np.clip(img,0,1)*255+0.5).astype(np.uint8)).save(os.path.join(out,name), quality=95)

# 1) Tahoe Dusk: rolling hills under a dusk sky
sky = grad([(0,'0b1026'),(0.35,'2a1f5c'),(0.62,'b4507a'),(0.8,'f29a76'),(1,'f7c59f')], v*1.05)
img = sky.copy()
# soft sun glow
d = np.sqrt(((u-0.68)*1.78)**2+(v-0.55)**2); img += hexc('ffb38a')*np.exp(-(d/0.16)**2)[...,None]*0.35
layers = [ (0.58,'7a3b78','4a2463',0.030,2.1,0.3), (0.66,'5a2a6e','331a55',0.035,1.6,1.7),
           (0.74,'3b1f5e','211444',0.040,2.6,4.0), (0.83,'24164a','140d30',0.045,1.9,2.2),
           (0.92,'140d32','0a0720',0.050,2.3,5.1) ]
for base,ctop,cbot,amp,f,ph in layers:
    crest = base + amp*np.sin(u*np.pi*f+ph) + amp*0.45*np.sin(u*np.pi*f*2.7+ph*1.9) + amp*0.2*np.sin(u*np.pi*f*6.1+ph)
    inside = smooth(crest-0.0015, crest+0.0015, v)
    depth = np.clip((v-crest)/0.25,0,1)
    col = lerp(hexc(ctop), hexc(cbot), depth)
    rim = np.exp(-((v-crest)/0.004)**2)*0.18   # light catching the hilltop
    col = col + rim[...,None]*hexc('ffc2a0')
    img = img*(1-inside[...,None]) + col*inside[...,None]
finish(img, 'kaa-tahoe-dusk.jpg')

# 2) Liquid Colour Field: Big Sur-like soft colour blobs, dark
img = grad([(0,'0a0d1f'),(1,'05060f')], v)
for cx,cy,r,c,a in [(0.25,0.35,0.42,'5b3df5',0.95),(0.7,0.3,0.38,'e04f8f',0.85),(0.55,0.75,0.45,'1fa2ff',0.8),
                    (0.9,0.8,0.3,'ff8a3d',0.6),(0.1,0.85,0.3,'2ee6c5',0.45)]:
    d = np.sqrt(((u-cx)*1.78)**2+((v-cy))**2)
    img += hexc(c)*(np.exp(-(d/r)**2)*a)[...,None]*0.55
img = img/ (1+img*0.35)
pil = Image.fromarray((np.clip(img,0,1)*255).astype(np.uint8)).filter(ImageFilter.GaussianBlur(18))
img = np.asarray(pil,np.float32)/255
finish(img, 'kaa-liquid-field.jpg')
print("ok")
