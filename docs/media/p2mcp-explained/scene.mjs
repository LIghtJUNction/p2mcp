/** p2mcp · One request, a complete round trip.
 * Original explanatory scene. All illustrated IDs and command output are examples.
 * Geometry, local actions and captions share the production timeline.
 */
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
const ROOT=path.dirname(fileURLToPath(import.meta.url));
const STORY=JSON.parse(fs.readFileSync(path.join(ROOT,'timeline.json'),'utf8'));
const P={paper:'#F3F2ED',ink:'#161D23',gray:'#717B83',line:'#CBD0CF',blue:'#3978EA',paleBlue:'#E0E9FA',orange:'#F47C4B',paleOrange:'#F9DDCE',white:'#FBFCFA',night:'#111A23',muted:'#ABB4C0'};
const C=(v,a=0,b=1)=>Math.max(a,Math.min(b,v));
const E=v=>{v=C(v);return v*v*(3-2*v)};
const O=v=>1-Math.pow(1-C(v),3);
const M=(a,b,p)=>a+(b-a)*p;
const R=(u,a,b)=>E((u-a)/(b-a));
function eventU(shotId,eventId){const s=STORY.shots.find(x=>x.id===shotId),e=STORY.events.find(x=>x.id===eventId);return (e.at-s.start)/(s.end-s.start)}
function alpha(ctx,v,fn){if(v<=0)return;ctx.save();ctx.globalAlpha*=C(v);fn();ctx.restore()}
function tx(ctx,s,x,y,size=48,color=P.ink,weight=500,align='left',font='CN'){
 ctx.fillStyle=color;ctx.textAlign=align;ctx.textBaseline='middle';ctx.font=`${weight} ${size}px "${font}"`;ctx.fillText(s,x,y);
}
function fit(ctx,s,x,y,size,max,color=P.ink,weight=500,align='left',font='CN'){
 ctx.font=`${weight} ${size}px "${font}"`;
 const w=ctx.measureText(s).width;tx(ctx,s,x,y,Math.min(size,size*max/Math.max(1,w)),color,weight,align,font);
}
function round(ctx,x,y,w,h,r=24,fill=P.white,stroke=null,lw=2){ctx.beginPath();ctx.roundRect(x,y,w,h,r);if(fill){ctx.fillStyle=fill;ctx.fill()}if(stroke){ctx.strokeStyle=stroke;ctx.lineWidth=lw;ctx.stroke()}}
function line(ctx,pts,color=P.line,width=4,progress=1,dash=[]){
 if(progress<=0)return;ctx.save();ctx.lineWidth=width;ctx.lineCap='round';ctx.lineJoin='round';ctx.strokeStyle=color;ctx.setLineDash(dash);ctx.beginPath();
 const lengths=[];let total=0;for(let i=1;i<pts.length;i++){const l=Math.hypot(pts[i][0]-pts[i-1][0],pts[i][1]-pts[i-1][1]);lengths.push(l);total+=l}
 let remain=total*C(progress);ctx.moveTo(...pts[0]);for(let i=1;i<pts.length;i++){const l=lengths[i-1];if(remain>=l){ctx.lineTo(...pts[i]);remain-=l}else{ctx.lineTo(M(pts[i-1][0],pts[i][0],remain/l),M(pts[i-1][1],pts[i][1],remain/l));break}}ctx.stroke();ctx.restore();
}
function curve(ctx,ax,ay,bx,by,color=P.line,lw=4){ctx.strokeStyle=color;ctx.lineWidth=lw;ctx.lineCap='round';ctx.beginPath();ctx.moveTo(ax,ay);ctx.bezierCurveTo(M(ax,bx,.4),ay,M(ax,bx,.6),by,bx,by);ctx.stroke()}
function atPath(pts,p){const lens=pts.slice(1).map((b,i)=>Math.hypot(b[0]-pts[i][0],b[1]-pts[i][1]));let rem=lens.reduce((a,b)=>a+b,0)*C(p);for(let i=0;i<lens.length;i++){if(rem<=lens[i])return [M(pts[i][0],pts[i+1][0],rem/lens[i]),M(pts[i][1],pts[i+1][1],rem/lens[i])];rem-=lens[i]}return pts.at(-1)}
function dot(ctx,x,y,r,color){ctx.fillStyle=color;ctx.beginPath();ctx.arc(x,y,r,0,Math.PI*2);ctx.fill()}
function arrow(ctx,x,y,angle,color=P.ink,size=13){ctx.save();ctx.translate(x,y);ctx.rotate(angle);line(ctx,[[-size,-size],[0,0],[-size,size]],color,4);ctx.restore()}
function chip(ctx,s,x,y,color=P.blue,scale=1){ctx.save();ctx.translate(x,y);ctx.scale(scale,scale);ctx.font='600 26px "Space"';const w=ctx.measureText(s).width+36;round(ctx,-w/2,-24,w,48,24,color);tx(ctx,s,0,0,26,P.white,600,'center','Space');ctx.restore()}
function packet(ctx,x,y,{w=126,h=88,color=P.blue,id='R1',rotate=0,scale=1,opened=0}={}){
 ctx.save();ctx.translate(x,y);ctx.rotate(rotate);ctx.scale(scale,scale);
 // One source record, with a persistent ID; the fold is its visible identity.
 ctx.shadowColor='#00000016';ctx.shadowBlur=24;ctx.shadowOffsetY=12;
 round(ctx,-w/2,-h/2,w,h,15,color);ctx.shadowColor='transparent';
 line(ctx,[[-w/2+18,-h/2+22],[w/2-18,-h/2+22]],'#ffffff80',3);
 tx(ctx,id,-w/2+18,h/2-26,25,P.white,600,'left','Space');
 ctx.beginPath();ctx.moveTo(w/2-32,-h/2);ctx.lineTo(w/2-32,-h/2+28);ctx.lineTo(w/2,-h/2+28);ctx.closePath();ctx.fillStyle='#ffffff44';ctx.fill();ctx.restore();
}
function terminal(ctx,x,y,w=410,h=234,{active=false,content='>_',label='Codex',dark=false}={}){
 const bg=dark?'#202B36':P.white,fg=dark?P.white:P.ink;
 round(ctx,x-w/2,y-h/2,w,h,24,bg,dark?'#3E4B58':P.line,2);
 tx(ctx,label,x-w/2+30,y-h/2+34,27,dark?P.muted:P.gray,500,'left','Space');
 dot(ctx,x+w/2-30,y-h/2+32,6,active?P.orange:(dark?'#596875':'#B6BFBD'));
 tx(ctx,content,x-w/2+30,y+16,58,fg,500,'left','Mono');
}
function bridge(ctx,x,y,{scale=1,dark=false,open=0,label=true}={}){
 ctx.save();ctx.translate(x,y);ctx.scale(scale,scale);const ink=dark?P.white:P.ink;
 // Offset faces expose the actual two interfaces of one bridge.
 round(ctx,-73-open*22,-111,76,222,22,dark?'#213447':P.paleBlue,null);
 round(ctx,-3+open*22,-111,76,222,22,dark?'#51392F':P.paleOrange,null);
 line(ctx,[[-26-open*22,-80],[-49-open*22,-80],[-49-open*22,80],[-26-open*22,80]],P.blue,8);
 line(ctx,[[26+open*22,-80],[49+open*22,-80],[49+open*22,80],[26+open*22,80]],P.orange,8);
 line(ctx,[[-25,-14],[25,-14]],ink,6);arrow(ctx,25,-14,0,ink,9);
 line(ctx,[[25,18],[-25,18]],ink,6);arrow(ctx,-25,18,Math.PI,ink,9);
 if(label)tx(ctx,'p2mcp',0,157,49,ink,600,'center','Space');ctx.restore();
}
function ai(ctx,x,y,{scale=1,dark=false,label=true,phase=0}={}){
 ctx.save();ctx.translate(x,y);ctx.scale(scale,scale);
 const fg=dark?P.white:P.ink;
 // A deliberate four-way response glyph, not a brain or a particle cloud.
 ctx.strokeStyle=fg;ctx.lineWidth=18;ctx.lineCap='round';
 const r=54;for(let i=0;i<4;i++){const a=i*Math.PI/2;ctx.save();ctx.rotate(a);ctx.beginPath();ctx.moveTo(0,-r-36);ctx.bezierCurveTo(0,-22,22,0,r+36,0);ctx.stroke();ctx.restore()}
 if(phase>0)dot(ctx,0,0,10+5*Math.sin(phase),P.orange);
 if(label)tx(ctx,'外部 AI',0,156,48,fg,600,'center');ctx.restore();
}
function heading(ctx,first,second,u,dark=false){
 const a=O(u/.12),fg=dark?P.white:P.ink;alpha(ctx,a,()=>{tx(ctx,first,124,M(134,118,a),86,fg,700);if(second)tx(ctx,second,126,208,42,dark?P.muted:P.gray,400)})
}
function overview(ctx,{dark=false,active=0,request=0,reply=0,tool=0,labels=true,small=false}={}){
 const y=555,lc=395,bc=970,rc=1535;
 curve(ctx,lc+205,y-24,bc-88,y-24,dark?'#445362':P.line,4);
 curve(ctx,bc+88,y-24,rc-120,y-24,dark?'#445362':P.line,4);
 if(labels){tx(ctx,'模型 API',685,465,34,dark?P.muted:P.gray,500,'center','CN');tx(ctx,'MCP',1245,465,36,dark?P.muted:P.gray,500,'center','Space')}
 terminal(ctx,lc,y,410,234,{dark,active:tool>0,content:tool>0?'$ pwd':'>_'});bridge(ctx,bc,y,{dark,open:active*.3});ai(ctx,rc,y,{dark,phase:active?request*20:0});
 if(labels){tx(ctx,'工具运行器',lc,y+182,40,dark?P.muted:P.gray,400,'center');}
 if(request>0 && request<1)packet(ctx,M(lc+220,rc-140,request),y-24,{color:P.blue,scale:.72,id:'R1'});
 if(reply>0 && reply<1)packet(ctx,M(rc-140,lc+220,reply),y+48,{color:P.orange,scale:.72,id:'call'});
}
function field(ctx,x,y,w,title,body,color,u){
 ctx.save();ctx.translate(x,y);ctx.transform(1,0,-.055*(1-u),1,0,0);
 round(ctx,0,0,w,116,20,P.white);
 round(ctx,0,0,10,116,5,color);
 tx(ctx,title,35,37,31,P.gray,500,'left','Space');tx(ctx,body,35,82,37,P.ink,500);ctx.restore();
}

function intro(ctx,t,u){
 const a=O(u/.2);tx(ctx,'p2mcp',124,276,190,P.ink,600,'left','Space');
 alpha(ctx,a,()=>tx(ctx,'一次请求，完整往返。',132,437,69,P.ink,700));
 alpha(ctx,R(u,.08,.25),()=>tx(ctx,'模型 API  ↔  MCP',136,538,42,P.gray,500));
 // Two semicircular routes, with direction encoded by motion, resolve to the bridge.
 const x=1394,y=450,r=228,p=(t*.115)%1;
 ctx.lineWidth=4;ctx.strokeStyle=P.line;ctx.beginPath();ctx.ellipse(x,y,r,177,0,0,Math.PI*2);ctx.stroke();
 for(const [s,color,id] of [[p,P.blue,'R1'],[(p+.5)%1,P.orange,'call']]){const an=s*Math.PI*2;packet(ctx,x+Math.cos(an)*r,y+Math.sin(an)*177,{color,id,scale:.7,rotate:.12*Math.sin(an)})}
 bridge(ctx,x,y,{scale:1.15,label:false,open:.25});
 alpha(ctx,R(u,.4,.58),()=>{round(ctx,132,708,1136,106,20,P.ink);tx(ctx,'p2mcp wrap codex',174,760,56,P.white,500,'left','Mono');tx(ctx,'从模型接口接入',1330,760,39,P.gray,500)});
}
function roles(ctx,t,u){
 heading(ctx,'谁回答，谁执行？','把两件事放回各自的位置。',u);
 const launch=eventU('roles','request_depart');const request=R(u,launch-.02,launch+.27);overview(ctx,{request:request<1?request:0,active:1});
 alpha(ctx,R(u,.1,.25),()=>{tx(ctx,'执行 · 上下文',395,827,50,P.ink,600,'center');line(ctx,[[220,782],[570,782]],P.ink,3)});
 alpha(ctx,R(u,.4,.56),()=>{tx(ctx,'读取 · 决策',1535,827,50,P.ink,600,'center');line(ctx,[[1360,782],[1710,782]],P.orange,3)});
 if(u>.56)packet(ctx,1395,531,{scale:.72});
}
function launch(ctx,t,u){
 heading(ctx,'从模型这一端，接入。','wrap 选择适配器，启动原来的 Codex。',u);
 const a=R(u,.1,.26),b=R(u,.34,.54);
 round(ctx,124,300,1672,144,24,P.ink);tx(ctx,'$',164,372,58,P.orange,500,'left','Mono');
 tx(ctx,'p2mcp',232,372,58,P.white,500,'left','Mono');
 alpha(ctx,a,()=>tx(ctx,'wrap',466,372,58,P.orange,500,'left','Mono'));
 alpha(ctx,R(u,.19,.33),()=>tx(ctx,'codex',654,372,58,P.white,500,'left','Mono'));
 alpha(ctx,b,()=>{line(ctx,[[782,444],[782,510],[970,510],[970,555]],P.orange,5);arrow(ctx,970,555,Math.PI/2,P.orange,11)});
 terminal(ctx,400,670,430,230,{content:'>_'});bridge(ctx,1050,670,{scale:.72,label:false});
 line(ctx,[[615,670],[985,670]],P.blue,5,R(u,.44,.62));arrow(ctx,980,670,0,P.blue,13);
 alpha(ctx,R(u,.47,.65),()=>{tx(ctx,'127.0.0.1:7330',1336,630,47,P.ink,600,'center','Space');tx(ctx,'/v1/responses',1336,699,42,P.blue,500,'center','Mono');tx(ctx,'配置示例',1336,763,30,P.gray,400,'center')});
 if(u>.65 && u<.9)packet(ctx,M(630,960,R(u,.65,.88)),670,{scale:.64});
}
function request(ctx,t,u){
 const fg=P.white;heading(ctx,'请求里，有什么？','一条原生请求，携带回答所需的上下文。',u,true);
 const expand=R(u,.08,.3);const x=M(770,476,expand),y=M(520,378,expand);
 // The blue request is expanded, not replaced with unconnected decorative tiles.
 for(let i=2;i>=0;i--){const off=i*26*(1-expand);const yy=y+i*(142*expand)+off;
  alpha(ctx,M(.6,1,expand),()=>field(ctx,x+off,yy,Math.max(350,M(350,920,expand)),['instructions','input','tools'][i],['指令与任务约束','消息与工具结果','可调用工具的定义'][i],P.blue,expand));
 }
 alpha(ctx,1-expand,()=>packet(ctx,1035,520,{scale:1.25}));
 alpha(ctx,expand,()=>{chip(ctx,'request_id · R1',1550,421,P.blue);tx(ctx,'请求队列',1550,524,44,P.muted,400,'center');for(let i=0;i<3;i++)round(ctx,1486+i*17,573+i*14,112,76,12,i===2?P.blue:'#344451')});
 const recv=eventU('request','receive_ready');const rec=R(u,recv-.1,recv+.05);
 alpha(ctx,rec,()=>{round(ctx,480,840,920,85,18,P.blue);tx(ctx,'receive',940,881,49,P.white,600,'center','Space')});
 alpha(ctx,R(u,.71,.83),()=>{line(ctx,[[1410,848],[1550,848],[1550,750]],P.blue,4);arrow(ctx,1550,750,-Math.PI/2,P.blue,10)});
}
function respond(ctx,t,u){
 heading(ctx,'回答，可以是一项操作。','外部 AI 决定做什么，respond 把回答送回。',u,true);
 const a=R(u,.07,.2),b=R(u,.35,.48),c=R(u,.62,.8);
 alpha(ctx,a,()=>{tx(ctx,'respond',132,357,124,P.orange,600,'left','Space');tx(ctx,'工具调用',140,474,51,P.white,600)});
 alpha(ctx,b,()=>{round(ctx,836,290,958,360,26,'#202C38');tx(ctx,'exec_command',884,369,57,P.white,500,'left','Mono');line(ctx,[[884,430],[1748,430]],'#3A4755',2);tx(ctx,'{"cmd": "pwd"}',884,514,58,P.orange,500,'left','Mono');tx(ctx,'示意工具调用',884,605,30,P.muted,400)});
 line(ctx,[[836,720],[440,720],[440,824]],P.orange,5,c);if(c>.99)arrow(ctx,440,824,Math.PI/2,P.orange,11);
 if(c>0){round(ctx,126,823,629,97,20,P.paleOrange);tx(ctx,'原生模型响应',440,870,46,P.ink,600,'center');tx(ctx,'返回 Codex',950,870,47,P.white,500)};
 if(u>.63&&u<.86)packet(ctx,M(1490,830,R(u,.63,.86)),720,{color:P.orange,id:'call',scale:.68});
}
function execute(ctx,t,u){
 heading(ctx,'操作，在 Codex 里发生。','工具返回结果，再进入下一次模型请求。',u);
 const res=eventU('execute','tool_output'),next=eventU('execute','next_request');
 const a=R(u,.04,.17),b=R(u,res-.04,res+.03),c=R(u,next-.19,next+.02);
 // Left is a real execution ownership boundary, not a gateway execution claim.
 round(ctx,124,297,760,565,30,P.white,P.line,2);tx(ctx,'Codex',170,350,40,P.ink,600,'left','Space');
 line(ctx,[[170,398],[836,398]],P.line,2);
 tx(ctx,'$ pwd',176,495,73,P.ink,500,'left','Mono');
 alpha(ctx,b,()=>{tx(ctx,'/work/project',176,622,59,P.blue,500,'left','Mono');tx(ctx,'示例输出',176,705,33,P.gray,400)});
 const incoming=[[1530,490],[1240,490],[1240,535],[884,535]],outgoing=[[884,670],[990,670],[990,622],[1515,622]];
 line(ctx,incoming,P.orange,5,a);if(a>.99)arrow(ctx,884,535,Math.PI,P.orange,12);
 if(u>.04&&u<.17)packet(ctx,...atPath(incoming,a),{id:'call',color:P.orange,scale:.66});
 line(ctx,outgoing,P.blue,5,c);if(c>.99)arrow(ctx,1515,622,0,P.blue,12);
 alpha(ctx,R(u,.4,.53),()=>tx(ctx,'工具结果 → 下一次请求',1183,876,43,P.ink,500,'center'));
 if(u>.41)packet(ctx,...atPath(outgoing,c),{id:'R2',color:P.blue,scale:.69});
 bridge(ctx,1114,578,{scale:.8});ai(ctx,1618,578,{scale:.78});
}
function continuity(ctx,t,u){
 heading(ctx,'请求会更新，会话继续。','conversation_id 关联同一会话的多次请求。',u);
 const a=R(u,.05,.17),b=R(u,.19,.32),c=R(u,.34,.47),d=R(u,.48,.61);
 line(ctx,[[250,518],[1680,518]],P.blue,5,a);tx(ctx,'conversation_id',960,338,61,P.ink,600,'center','Space');
 const xs=[400,960,1520];for(let i=0;i<3;i++){
  const pr=[a,b,c][i];alpha(ctx,pr,()=>{dot(ctx,xs[i],518,12,P.blue);packet(ctx,xs[i],628,{w:166,h:104,id:'R'+(i+1),scale:1});tx(ctx,'request_id',xs[i],750,39,P.gray,500,'center','Space')});
 }
 alpha(ctx,d,()=>{round(ctx,296,826,1328,102,22,P.ink);tx(ctx,'保留前文',340,878,44,P.white,500);tx(ctx,'+',616,878,42,P.muted,400,'left','Space');tx(ctx,'cursor',702,878,46,P.blue,600,'left','Space');tx(ctx,'→',920,878,46,P.muted,400);tx(ctx,'只读新增内容',1020,878,44,P.white,500)});
}
function remote(ctx,t,u){
 heading(ctx,'把入口，延伸到远端。','SSMCP 可选；p2mcp 负责模型协议与 MCP 的桥接。',u);
 const a=R(u,.08,.18),b=R(u,.15,.29),c=R(u,.4,.52);
 // One local boundary contains both harness and bridge. SSMCP sits on the MCP path.
 round(ctx,124,332,956,480,32,P.white,P.line,2);tx(ctx,'本地',170,389,35,P.gray,500);
 terminal(ctx,374,566,360,196,{content:'>_'});bridge(ctx,846,568,{scale:.77});
 line(ctx,[[554,566],[781,566]],P.blue,5,a);
 line(ctx,[[910,568],[1163,568]],P.blue,4,b,[9,10]);
 alpha(ctx,b,()=>{round(ctx,1162,492,244,152,24,P.ink);tx(ctx,'SSMCP',1284,568,43,P.white,600,'center','Space');tx(ctx,'远程发布',1284,704,34,P.gray,400,'center')});
 line(ctx,[[1406,568],[1543,568]],P.blue,4,b,[9,10]);ai(ctx,1660,568,{scale:.67});
 alpha(ctx,c,()=>{line(ctx,[[170,860],[1750,860]],P.line,2);tx(ctx,'执行权限由工具运行器的启动配置决定',960,914,46,P.ink,500,'center')});
}
function close(ctx,t,u){
 const a=R(u,.02,.17);alpha(ctx,a,()=>{tx(ctx,'p2mcp',124,238,151,P.ink,600,'left','Space');tx(ctx,'模型 API  ↔  MCP',131,373,53,P.gray,500)});
 ctx.save();ctx.translate(0,55);overview(ctx,{request:((t*.16)%1),reply:((t*.16+.52)%1),active:1});ctx.restore();
 alpha(ctx,R(u,.23,.4),()=>{tx(ctx,'接住请求。交换回答。继续工作。',960,858,58,P.ink,700,'center');tx(ctx,'github.com/LIghtJUNction/p2mcp',960,941,32,P.gray,500,'center','Space')});
}
const SCENES=[intro,roles,launch,request,respond,execute,continuity,remote,close];
export function render(ctx,seconds,width,height,compiled){
 ctx.save();ctx.scale(width/1920,height/1080);
 const clip=STORY.shots.find(s=>seconds>=s.start&&seconds<s.end)??STORY.shots.at(-1);
 const ix=STORY.shots.indexOf(clip),t=seconds-clip.start,d=clip.end-clip.start,u=C(t/d);
 const dark=ix===3||ix===4;ctx.fillStyle=dark?P.night:P.paper;ctx.fillRect(0,0,1920,1080);
 // Temporal transitions use the same canvas; titles never slide over a previous claim.
 SCENES[ix](ctx,t,u);
 const caption=(STORY.captions??[]).find(c=>seconds>=c.start&&seconds<c.end);
 if(caption){const captionColor=dark?P.white:P.ink;const lines=caption.text.split('\n');
   const h=lines.length*55+24;const top=1080-h-36;
   const g=ctx.createLinearGradient(0,top-22,0,1080);g.addColorStop(0,dark?'#111a2300':'#f3f2ed00');g.addColorStop(.24,dark?'#111a23f2':'#f3f2edf2');g.addColorStop(1,dark?P.night:P.paper);ctx.fillStyle=g;ctx.fillRect(0,top-22,1920,h+22);
   for(let j=0;j<lines.length;j++)fit(ctx,lines[j],960,top+38+j*55,47,1700,captionColor,500,'center');
 }
 ctx.restore();
}

export function renderPreview(ctx,seconds,width,height){
 ctx.save();ctx.scale(width/1920,height/1080);ctx.fillStyle=P.paper;ctx.fillRect(0,0,1920,1080);
 tx(ctx,'p2mcp',128,177,129,P.ink,600,'left','Space');tx(ctx,'一次请求，完整往返',1794,190,51,P.gray,500,'right');
 // A readable seven-second cycle summarises the same ownership and direction.
 const phase=(seconds%7)/7;overview(ctx,{request:phase<.43?phase/.43:0,reply:phase>=.43&&phase<.83?(phase-.43)/.4:0,tool:phase>.83?1:0,active:1});
 const label=phase<.43?'receive · 读取模型请求':phase<.83?'respond · 返回文本或工具调用':'Codex 执行工具，结果进入下一轮';
 tx(ctx,label,960,839,57,P.ink,600,'center');
 round(ctx,790,923,340,76,38,P.ink);tx(ctx,'观看完整解析  ↗',960,962,35,P.white,500,'center');ctx.restore();
}
