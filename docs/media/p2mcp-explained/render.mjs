#!/usr/bin/env node
import {createRequire} from 'node:module';
import {readFileSync,mkdirSync,writeFileSync} from 'node:fs';
import path from 'node:path';
import {fileURLToPath} from 'node:url';
import {spawn} from 'node:child_process';
import {once} from 'node:events';
const ROOT=path.dirname(fileURLToPath(import.meta.url));
const require=createRequire(import.meta.url);
let canvasLib;
try{canvasLib=require('@napi-rs/canvas')}catch{canvasLib=require(path.join(process.env.CODEX_PRIMARY_RUNTIME_NODE_MODULES,'@napi-rs/canvas'))}
const {createCanvas,GlobalFonts}=canvasLib;
GlobalFonts.registerFromPath('/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc','CN');
GlobalFonts.registerFromPath('/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc','CN');
GlobalFonts.registerFromPath('/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf','Mono');
if(!GlobalFonts.registerFromPath(path.join(ROOT,'fonts/SpaceGrotesk.ttf'),'Space'))GlobalFonts.registerFromPath('/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf','Space');
const {render,renderPreview}=await import('./scene.mjs');
const story=JSON.parse(readFileSync(path.join(ROOT,'timeline.json'),'utf8'));
const args=process.argv.slice(2),get=(k,d)=>args.includes(k)?args[args.indexOf(k)+1]:d;
const preview=args.includes('--teaser');const W=+get('--width',1920),H=Math.round(W*9/16);const FPS=+get('--fps',30);
const out=path.resolve(get('--out',path.join(ROOT,'out/p2mcp-explained.mp4')));mkdirSync(path.dirname(out),{recursive:true});
const cv=createCanvas(W,H),ctx=cv.getContext('2d');
function frame(t){ctx.reset();(preview?renderPreview:render)(ctx,t,W,H)}
if(args.includes('--still')){frame(+get('--still',0));writeFileSync(out,cv.toBuffer('image/png'));console.log(out);process.exit(0)}
const from=+get('--from',0),duration=+get('--duration',preview?7:story.duration),N=Math.round(duration*FPS);
const fargs=['-hide_banner','-loglevel','warning','-y','-f','rawvideo','-pixel_format','rgba','-video_size',`${W}x${H}`,'-framerate',String(FPS),'-i','pipe:0'];
const audio=get('--audio',null);if(audio)fargs.push('-i',audio);
fargs.push('-map','0:v:0','-c:v','libx264','-pix_fmt','yuv420p','-crf','19','-preset','fast','-threads','4');
if(audio)fargs.push('-map','1:a:0','-af','apad','-c:a','aac','-b:a','192k');else fargs.push('-an');
fargs.push('-t',String(duration),'-movflags','+faststart',out);
const ff=spawn('ffmpeg',fargs,{stdio:['pipe','inherit','inherit']});let err;ff.stdin.on('error',e=>err=e);
const done=new Promise((res,rej)=>{ff.on('error',rej);ff.on('exit',code=>code===0?res():rej(Error(`ffmpeg exit ${code}`)))});
for(let n=0;n<N;n++){if(err)throw err;frame(from+n/FPS);if(!ff.stdin.write(cv.data()))await once(ff.stdin,'drain');if(n%Math.round(FPS*5)===0)console.log(`${n}/${N} frames`)}
ff.stdin.end();await done;console.log(JSON.stringify({out,duration,width:W,height:H,fps:FPS}));
