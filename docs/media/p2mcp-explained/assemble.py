#!/usr/bin/env python3
"""Compile one timeline from measured narration and mix its sparse action sounds."""
import json, math, wave
from pathlib import Path
import numpy as np

ROOT=Path(__file__).resolve().parent
voice=json.loads((ROOT/'audio/narration.json').read_text())
names=['intro','roles','launch','request','respond','execute','continuity','remote','close']
purposes=[
 'Introduce a request and answer that complete a round trip through p2mcp.',
 'Separate the harness execution/context role from the external AI decision role.',
 'Show wrap selecting the adapter and routing Codex to the local Responses endpoint.',
 'Expand one request into instructions, history and tool definitions, then read it with receive.',
 'Construct a tool call with respond and return it as the native model response.',
 'Execute the illustrative command in Codex, then send its actual-shaped output in a new request.',
 'Preserve one conversation while request IDs change; explain cursor history retention.',
 'Extend only the MCP side through optional SSMCP and locate execution permissions at the harness.',
 'Resolve the full request/response cycle and give the project destination.'
]
shot=[];captions=[];cursor=0.;events=[]
for i,(name,seg) in enumerate(zip(names,voice['segments'])):
 d=math.ceil((seg['duration']+(2.2 if i==8 else 1.0))*30)/30
 s={'id':name,'start':round(cursor,6),'end':round(cursor+d,6),'voice_start':round(cursor+.35,6),'voice_file':'audio/'+Path(seg['wav']).name,'purpose':purposes[i]}
 shot.append(s)
 for j,c in enumerate(seg['captions']):
  end=min(c['end']+.16,seg['captions'][j+1]['start']-.04 if j+1<len(seg['captions']) else d-.15)
  captions.append({'id':f'{name}-{j+1}','start':round(cursor+.35+c['start'],6),'end':round(cursor+.35+end,6),'text':c['text']})
 cursor+=d
timeline={'duration':round(cursor,6),'fps':30,'shots':shot,'captions':captions,'evidence':'Illustrated mechanism based on p2mcp source 517fffc35ddb7fa96aa27d551f545288894433ef. R1/R2/R3 and /work/project are examples.'}

# Event times are deliberately shared by picture, cue mix and inspection data.
event_specs=[('request_depart','roles',.29),('wrap_route','launch',.52),('receive_ready','request',.65),('respond_ready','respond',.4),('tool_output','execute',.28),('next_request','execute',.6),('request_r2','continuity',.29),('remote_publish','remote',.26)]
for eid,sid,f in event_specs:
 s=next(x for x in shot if x['id']==sid)
 events.append({'id':eid,'at':round(s['start']+(s['end']-s['start'])*f,6),'kind':'illustrated-mechanism'})
timeline['events']=events
(ROOT/'timeline.json').write_text(json.dumps(timeline,ensure_ascii=False,indent=2)+'\n')
plan={'schema_version':1,'video':{'width':1920,'height':1080,'fps':30,'duration':timeline['duration'],'audio':'required','codec':'h264','pixel_format':'yuv420p'},'shots':[{**{k:s[k] for k in ('id','start','end','purpose')},'focal_subject':s['id'],'camera_reason':'Hold the causal relation; change framing at the next explanatory unit.'} for s in shot],'events':events,'sound_cues':[{'id':e['id'],'event':e['id'],'duration':.4} for e in events],'text':[]}
for c in captions:
 plan['text'].append({'id':c['id'],'text':c['text'],'enter':c['start'],'readable_from':c['start'],'readable_until':c['end'],'exit':c['end'],'min_hold':max(.5,min(1.6,c['end']-c['start'])),'bounds':{'x':110,'y':974,'width':1700,'height':65}})
(ROOT/'plan.json').write_text(json.dumps(plan,ensure_ascii=False,indent=2)+'\n')

SR=48000;N=round(timeline['duration']*SR);v=np.zeros(N,dtype=np.float64);fx=np.zeros((N,2),dtype=np.float64)
for s,seg in zip(shot,voice['segments']):
 with wave.open(str(ROOT/s['voice_file']),'rb') as w:
  assert w.getframerate()==SR and w.getnchannels()==1 and w.getsampwidth()==2
  a=np.frombuffer(w.readframes(w.getnframes()),dtype='<i2').astype(np.float64)/32768
 start=round(s['voice_start']*SR);v[start:start+len(a)]+=a
# Small, original pair of plucked tones distinguishes a transfer from a result.
for i,e in enumerate(events):
 t=np.arange(round(.4*SR))/SR;f=523.25 if e['id'] in ['tool_output','next_request'] else 392.
 a=.028*np.sin(2*np.pi*f*t)*np.exp(-t*18)+.011*np.sin(2*np.pi*f*2.01*t)*np.exp(-t*29)
 a*=np.minimum(1,t/.006);pan=.3 if i%2==0 else -.3;start=round(e['at']*SR)
 fx[start:start+len(t),0]+=a*math.sqrt((1-pan)/2);fx[start:start+len(t),1]+=a*math.sqrt((1+pan)/2)
mix=np.column_stack((v,v))+fx
def wav(p,a):
 with wave.open(str(p),'wb') as w:
  w.setnchannels(1 if a.ndim==1 else a.shape[1]);w.setsampwidth(2);w.setframerate(SR);w.writeframes((np.clip(a,-.999,.999)*32767).astype('<i2').tobytes())
out=ROOT/'out';out.mkdir(exist_ok=True);wav(out/'voice.wav',v);wav(out/'effects.wav',fx);wav(out/'mix-raw.wav',mix)
def stamp(s,sep=','):
 n=round(s*1000);return f'{n//3600000:02d}:{n//60000%60:02d}:{n//1000%60:02d}{sep}{n%1000:03d}'
(out/'p2mcp-explained.zh-CN.srt').write_text('\n\n'.join(f'{i+1}\n{stamp(c["start"])} --> {stamp(c["end"])}\n{c["text"]}' for i,c in enumerate(captions))+'\n')
(out/'p2mcp-explained.zh-CN.vtt').write_text('WEBVTT\n\n'+'\n\n'.join(f'{stamp(c["start"],".")} --> {stamp(c["end"],".")}\n{c["text"]}' for c in captions)+'\n')
print(json.dumps({'duration':timeline['duration'],'shots':shot,'captions':len(captions),'peak_dbfs':20*np.log10(np.max(np.abs(mix)))},ensure_ascii=False,indent=2))
