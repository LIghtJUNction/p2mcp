#!/usr/bin/env python3
"""Align authored phrase captions to provider word boundaries."""
from pathlib import Path
import json

ROOT=Path(__file__).resolve().parent
PHRASES=[
    [('你在 Codex 里输入任务。','你在 Codex 里输入任务。'),
     ('模型的回答，能交给另一个 AI 来完成吗？','模型的回答，能交给另一个 AI 来完成吗？'),
     ('P two M C P，把这条连接接通了。','p2mcp，把这条连接接通了。')],
    [('先看分工。','先看分工。'),
     ('Codex 整理上下文、提供工具，并执行操作。','Codex 整理上下文、提供工具，并执行操作。'),
     ('外部 AI 负责读取请求，','外部 AI 负责读取请求，'),
     ('决定接下来做什么。','决定接下来做什么。')],
    [('运行 P two M C P wrap Codex。','运行 p2mcp wrap codex。'),
     ('启动适配器把模型请求接到本地接口。','启动适配器把模型请求接到本地接口。'),
     ('Codex 发出的，仍然是它熟悉的模型协议。','Codex 发出的，仍然是它熟悉的模型协议。')],
    [('一条请求里，带着指令、','一条请求里，带着指令、'),
     ('对话历史和工具定义。','对话历史和工具定义。'),
     ('P two M C P 把请求放进队列。','p2mcp 把请求放进队列。'),
     ('外部 AI 用 receive，读取这些内容。','外部 AI 用 receive，读取这些内容。')],
    [('想执行操作，就用 respond 返回工具调用。','想执行操作，就用 respond 返回工具调用。'),
     ('比如，请 exec command 执行 P W D。','比如，请 exec_command 执行 pwd。'),
     ('P two M C P 把它编码回原来的模型响应。','p2mcp 把它编码回原来的模型响应。')],
    [('真正运行命令的是 Codex。','真正运行命令的是 Codex。'),
     ('工具输出进入上下文，','工具输出进入上下文，'),
     ('再组成下一条模型请求。','再组成下一条模型请求。'),
     ('外部 AI 读到真实结果，就能继续决策。','外部 AI 读到真实结果，就能继续决策。')],
    [('每次模型请求都有 request I D。','每次模型请求都有 request ID。'),
     ('同一会话的多次请求，由 conversation I D 关联。','同一会话的多次请求，由 conversation ID 关联。'),
     ('保留前文，再用 cursor 只读新增内容。','保留前文，再用 cursor 只读新增内容。'),
     ('历史改写时，回退完整读取。','历史改写时，回退完整读取。')],
    [('需要远程连接时，可以用 S S M C P 发布 M C P 入口。','需要远程连接时，可以用 SSMCP 发布 MCP 入口。'),
     ('执行权限取决于工具运行器的启动配置，','执行权限取决于工具运行器的启动配置，'),
     ('发布入口与运行工具各司其职。','发布入口与运行工具各司其职。')],
    [('接入模型接口，交换请求与回答，','接入模型接口，交换请求与回答，'),
     ('让现有工具继续工作。','让现有工具继续工作。'),
     ('这就是 P two M C P。','这就是 p2mcp。')],
]

def norm(s): return ''.join(c.casefold() for c in s if c.isalnum())

def main():
    file=ROOT/'narration.json'
    data=json.loads(file.read_text())
    for segment,phrases in zip(data['segments'],PHRASES,strict=True):
        words=[w for w in segment['word_boundaries'] if w['type']=='WordBoundary']
        normalized=''.join(norm(w['text']) for w in words)
        assert normalized==norm(segment['spoken_text']), (segment['id'],normalized,norm(segment['spoken_text']))
        assert ''.join(norm(p[0]) for p in phrases)==normalized,segment['id']
        locations=[]
        cursor=0
        for word in words:
            length=len(norm(word['text']))
            locations.append((cursor,cursor+length,word))
            cursor+=length
        offset=0
        captions=[]
        for spoken,display in phrases:
            stop=offset+len(norm(spoken))
            selected=[w for a,b,w in locations if a<stop and b>offset]
            captions.append({'start':round(selected[0]['offset']/1e7,5),
                'end':round((selected[-1]['offset']+selected[-1]['duration'])/1e7,5),
                'text':display,'alignment':'authored-phrase-to-synthesis-word-boundaries',
                'listening_verification':'not_reviewed'})
            offset=stop
        segment['captions']=captions
        media=Path(segment['mp3'])
        if not media.is_absolute(): media=ROOT/media.name
        media.with_suffix('.json').write_text(json.dumps(segment,ensure_ascii=False,indent=2))
    data['caption_note']='Phrase boundaries authored from meaning; timings taken from actual provider word metadata, with no character-rate interpolation.'
    file.write_text(json.dumps(data,ensure_ascii=False,indent=2))
    print('Refined',sum(len(s['captions']) for s in data['segments']),'captions')

if __name__=='__main__': main()
