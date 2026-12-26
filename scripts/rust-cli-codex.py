#!/usr/bin/python3
import sys,json,pathlib,re
if '--version' in sys.argv:
 print('codex-cli 0.154.0');sys.exit(0)
for line in sys.stdin:
 p=json.loads(line)
 if 'id' not in p:continue
 if p['method']=='config/read':
  path=pathlib.Path(p['params']['cwd'])/'.codex/config.toml'
  args=[];enabled=True
  if path.exists():
   for row in path.read_text().splitlines():
    if row.startswith('args = '):args=json.loads(row[7:])
    if row=='enabled = false':enabled=False
  result={'config':{'mcp_servers':{'memnive':{'command':'memnive','args':args,'enabled':enabled}}}} if args else {'config':{}}
 elif p['method']=='hooks/list':
  source=pathlib.Path.home()/'.codex/config.toml'
  content=source.read_text()
  match=re.search(r'"(memnive __hook --connection [^"]+)"',content)
  hooks=[]
  for event, digit in [('userPromptSubmit','a'),('stop','b'),('preToolUse','0'),('postToolUse','c')]:
   if not match:break
   digest='sha256:'+digit*64
   key='synthetic-'+event
   hooks.append({'key':key,'eventName':event,'sourcePath':str(source.resolve()),'handlerType':'command','currentHash':digest,'trustStatus':'trusted' if '[hooks.state."'+key+'"]' in content else 'untrusted','enabled':True,'isManaged':False,'command':match[1]})
  result={'data':[{'errors':[],'warnings':[],'hooks':hooks}]}
 elif p['method']=='config/batchWrite':result={'status':'ok'}
 else:result={}
 print(json.dumps({'id':p['id'],'result':result}),flush=True)
