#!/usr/bin/env python3
"""Original p2mcp explainer narration, using a public preset voice."""
import asyncio
import json
import os
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parent
sys.path.insert(0, str(ROOT / 'deps'))
import edge_tts
import edge_tts.communicate as ec

VOICE = 'zh-CN-YunxiNeural'
RATE = '+4%'
if os.environ.get('SSL_CERT_FILE'):
    ec.SSL_CTX.load_verify_locations(cafile=os.environ['SSL_CERT_FILE'])

SCRIPTS = [
    ('opening', '你在 Codex 里输入任务。模型的回答，能交给另一个 AI 来完成吗？P two M C P，把这条连接接通了。',
     '你在 Codex 里输入任务。模型的回答，能交给另一个 AI 来完成吗？p2mcp，把这条连接接通了。'),
    ('roles', '先看分工。Codex 整理上下文、提供工具，并执行操作。外部 AI 负责读取请求，决定接下来做什么。',
     '先看分工。Codex 整理上下文、提供工具，并执行操作。外部 AI 负责读取请求，决定接下来做什么。'),
    ('wrap', '运行 P two M C P wrap Codex。启动适配器把模型请求接到本地接口。Codex 发出的，仍然是它熟悉的模型协议。',
     '运行 p2mcp wrap codex。启动适配器把模型请求接到本地接口。Codex 发出的，仍然是它熟悉的模型协议。'),
    ('receive', '一条请求里，带着指令、对话历史和工具定义。P two M C P 把请求放进队列。外部 AI 用 receive，读取这些内容。',
     '一条请求里，带着指令、对话历史和工具定义。p2mcp 把请求放进队列。外部 AI 用 receive，读取这些内容。'),
    ('respond', '想执行操作，就用 respond 返回工具调用。比如，请 exec command 执行 P W D。P two M C P 把它编码回原来的模型响应。',
     '想执行操作，就用 respond 返回工具调用。比如，请 exec_command 执行 pwd。p2mcp 把它编码回原来的模型响应。'),
    ('execution', '真正运行命令的是 Codex。工具输出进入上下文，再组成下一条模型请求。外部 AI 读到真实结果，就能继续决策。',
     '真正运行命令的是 Codex。工具输出进入上下文，再组成下一条模型请求。外部 AI 读到真实结果，就能继续决策。'),
    ('conversation', '每次模型请求都有 request I D。同一会话的多次请求，由 conversation I D 关联。保留前文，再用 cursor 只读新增内容。历史改写时，回退完整读取。',
     '每次模型请求都有 request ID。同一会话的多次请求，由 conversation ID 关联。保留前文，再用 cursor 只读新增内容。历史改写时，回退完整读取。'),
    ('remote', '需要远程连接时，可以用 S S M C P 发布 M C P 入口。执行权限取决于工具运行器的启动配置，发布入口与运行工具各司其职。',
     '需要远程连接时，可以用 SSMCP 发布 MCP 入口。执行权限取决于工具运行器的启动配置，发布入口与运行工具各司其职。'),
    ('closing', '接入模型接口，交换请求与回答，让现有工具继续工作。这就是 P two M C P。',
     '接入模型接口，交换请求与回答，让现有工具继续工作。这就是 p2mcp。'),
]

def probe(path):
    return json.loads(subprocess.check_output(['ffprobe', '-v', 'error', '-show_entries',
        'format=duration:stream=codec_name,sample_rate,channels', '-of', 'json', str(path)]))

def phrase_captions(words):
    """Group by real synthesis word timestamps, preserving the received words."""
    groups, current = [], []
    for word in words:
        if word['type'] != 'WordBoundary':
            continue
        gap = 0 if not current else (word['offset'] - current[-1]['offset'] - current[-1]['duration']) / 1e7
        duration = 0 if not current else (word['offset'] + word['duration'] - current[0]['offset']) / 1e7
        if current and (gap > .29 or duration > 3.6):
            groups.append(current)
            current = []
        current.append(word)
    if current:
        groups.append(current)
    def join_words(group):
        text = ''
        for w in group:
            s = w['text']
            if text and text[-1].isascii() and s[0].isascii():
                text += ' '
            text += s
        for src,dst in [('P two M C P','p2mcp'),('P W D','pwd'),('exec command','exec_command'),
                        ('request I D','request ID'),('conversation I D','conversation ID'),
                        ('S S M C P','SSMCP'),('M C P','MCP')]:
            text=text.replace(src,dst)
        return text
    return [{'start': round(g[0]['offset']/1e7, 5),
             'end': round((g[-1]['offset']+g[-1]['duration'])/1e7, 5),
             'text': join_words(g), 'alignment': 'synthesis-word-boundary-metadata'} for g in groups]

async def generate(index, item, semaphore):
    key, spoken, display = item
    path = ROOT / f'{index+1:02d}-{key}.mp3'
    async with semaphore:
        c = edge_tts.Communicate(spoken, VOICE, rate=RATE, boundary='WordBoundary',
            proxy=os.environ.get('HTTPS_PROXY'), connect_timeout=15, receive_timeout=35,
            max_retries=1, retry_delay=1)
        metadata=[]
        with path.open('wb') as f:
            async for chunk in c.stream():
                if chunk['type']=='audio':
                    f.write(chunk['data'])
                else:
                    metadata.append(chunk)
        info=probe(path)
        duration=float(info['format']['duration'])
        subprocess.run(['ffmpeg', '-v', 'error', '-y', '-i', str(path), '-ar', '48000',
            '-ac', '1', str(path.with_suffix('.wav'))], check=True)
        captions=phrase_captions(metadata)
        result={'id':key, 'index':index+1, 'mp3':str(path), 'wav':str(path.with_suffix('.wav')),
            'spoken_text':spoken, 'display_text':display, 'duration':duration,
            'voice':VOICE, 'rate':RATE, 'probe':info, 'captions':captions,
            'word_boundaries':metadata, 'listening_review':'not_reviewed'}
        path.with_suffix('.json').write_text(json.dumps(result,ensure_ascii=False,indent=2))
        print(f'{index+1:02d} {key}: {duration:.3f}s ({path.stat().st_size} bytes)',flush=True)
        return result

async def main():
    semaphore=asyncio.Semaphore(3)
    results=await asyncio.gather(*(generate(i,item,semaphore) for i,item in enumerate(SCRIPTS)))
    output={'engine':'edge-tts 7.4.2', 'voice':VOICE, 'rate':RATE,
        'total_speech_duration':sum(x['duration'] for x in results), 'segments':results,
        'verification':{'decoded':'passed; ffmpeg to mono 48000 Hz PCM',
            'duration':'measured by ffprobe', 'word_alignment':'provider metadata; not auditioned',
            'pronunciation':'not_reviewed; no hearing input available',
            'listening':'not_reviewed'},
        'pronunciation_map':{'p2mcp':'P two M C P','SSMCP':'S S M C P','MCP':'M C P',
            'exec_command':'exec command','pwd':'P W D','request ID':'request I D',
            'conversation ID':'conversation I D'}}
    (ROOT/'narration.json').write_text(json.dumps(output,ensure_ascii=False,indent=2))
    print('TOTAL',output['total_speech_duration'],flush=True)

if __name__=='__main__':
    asyncio.run(main())
