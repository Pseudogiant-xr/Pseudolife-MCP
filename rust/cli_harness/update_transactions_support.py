"""The shared fixture of the updater transaction tests.

test_update_transactions.py and test_update_transactions_part2.py import it:
the Docker and backup stand-ins (DOCKER, BACKUP), the disposable host
(``host``), the native arm (``run_arm``) and the helpers both files read.
The two files run in different parity jobs, split by test function into
halves of about equal hosted Windows time: updater-1 and updater-2 there, cli
and cli-store on Linux and on the self-hosted lane.
"""
from contextlib import contextmanager
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import threading
import time

ROOT = Path(__file__).resolve().parents[2]
SERVICE = "pseudolife-daemon"
CHECKOUT_SCHEMA_PLAN = "rust/daemon/src/storage/schema_plan.json"
FILES = ("docker-compose.yml", "docker-compose.ghcr.yml", "docker-compose.rust-daemon.yml",
         "docker-compose.rust-shadow.yml", "docker-compose.rust-ghcr.yml", "Dockerfile.extractor")
ARCHIVED_PYTHON = ("ghcr.io/pseudogiant-xr/pseudolife-daemon@sha256:"
                   "1613e1bd0cb563e9119f0444ca97dea659fa143a16931f4c512f4959243fdcc8")


def _native_binary():
    candidate = os.environ.get("PSEUDOLIFE_UPDATE_TEST_BINARY") or os.environ.get("PSEUDOLIFE_RUST_BINARY")
    return str(Path(candidate).resolve()) if candidate else None


def _await_file(path, process):
    # Only a hang ends here. An update makes up to 90 stand-in calls before its
    # health check, each a new Python: 30 s of them on a slow Windows machine.
    deadline = time.monotonic() + 120
    while not path.exists() and time.monotonic() < deadline:
        assert process.poll() is None, "fixture exited before readiness"
        time.sleep(0.02)
    assert path.exists(), "fixture did not become ready"

# How both stand-ins write the state back. The updater passes an interrupt on
# to the stand-in it waits for: a write in place that is cut short there
# leaves an empty file, and every later call fails. Windows refuses to replace
# a file somebody is reading, as host()'s server does, so it writes in place.
SAVE = r'''
def save(path,state):
 import json,os
 if os.name=="nt":path.write_text(json.dumps(state));return
 new=path.with_name(path.name+"."+str(os.getpid()));new.write_text(json.dumps(state));os.replace(new,path)
'''


# Runs only inside the disposable home. Its sole authority is the explicit
# fixture-state path passed by the harness, never the caller's environment.
DOCKER = SAVE + r'''
import gzip,io,json,os,pathlib,sys,tarfile,time
p=pathlib.Path(os.environ["UPDATE_FIXTURE_STATE"])
s=json.loads(p.read_text());a=sys.argv[1:]
# curl inside the server's container, asked on stdin (issue #2740): the
# fixture's own server answers, and the state stays as it is.
if a[:2]==["exec","-i"] and a[3:4]==["curl"]:
 import re,urllib.request
 if a[2]!=s["running"]["Id"]:sys.stderr.write("Error response from daemon: No such container: "+a[2]);sys.exit(1)
 ask=dict(re.findall(r'^(url|header) = "(.*)"$',sys.stdin.read(),re.M))
 url=ask["url"].replace(":8765",":"+s["config"]["services"]["pseudolife-daemon"]["ports"][0]["published"])
 request=urllib.request.Request(url,headers=dict([ask["header"].split(": ",1)]) if "header" in ask else {})
 try:reply=urllib.request.build_opener(urllib.request.ProxyHandler({})).open(request,timeout=10);body=reply.read().decode()+"\n"+str(reply.status)
 except urllib.error.HTTPError as error:body="\n"+str(error.code)
 sys.stdout.write(body);sys.exit(0)
def models_overlay(s,files):
 # The Rust overlay that carries the models volume at /models: the checkout
 # one always, the release one when the row models it (models_overlay).
 return any(v.endswith("docker-compose.rust-daemon.yml") for v in files) or bool(
  s.get("models_overlay") and any(v.endswith("docker-compose.rust-ghcr.yml") for v in files))
s["calls"].append(a)
# The model provider settings each Compose call was given (fixture values).
if a[:1]==["compose"]:s.setdefault("provider_env",[]).append({k.upper():v for k,v in os.environ.items() if k.upper().startswith(("PSEUDOLIFE_DREAM_","PSEUDOLIFE_JUDGE_"))})
# mark: a file touched once the state is written; slow: then never return.
code=0;out="";mark=None;slow=False
# The stack's PostgreSQL container (the update's PostgreSQL step, issue
# #2170): in line with the release by default; a row that sets pg_release_hash
# models a release whose definition differs.
pg=s.get("postgres");PG="pseudolife-mcp-postgres"
PG_FACTS="os=debian\nos_version=12\nlibc=glibc 2.36\nicu=libicuuc.so.72\npg_major=18\npg_version=18.1-1.pgdg12+2\n"
def release_files(a):
 # A release archive's file: <...>/pseudolife-mcp/compose/<version>/<name>.
 return any(pathlib.Path(v).parent.parent.name=="compose" and pathlib.Path(v).parent.parent.parent.name=="pseudolife-mcp" for v in a)
# The local extractor in the image an older release built (cli/extractor_model.rs),
# on a disk with no room for a second copy of its model.
if s.get("old_extractor") and (a[-1].startswith("pseudolife-extractor:") or "pseudolife-extractor" in a or a[-1]=="fixture-extractor"):
 if a[:2]==["image","inspect"]:out="sha256:old-extractor"
 elif "ps" in a:out="fixture-extractor"
 elif a[0]=="inspect":out=json.dumps([{"State":{"Running":s["old_extractor"]!="stopped"}}])
 elif a[-1]=="copy":code=11;sys.stderr.write("extractor model: fixture disk is small\n")
 else:code=1;sys.stderr.write("unexpected extractor call\n")
elif a[:1]==["info"] and s.get("arm"):out="aarch64"
elif a[:2]==["image","inspect"] and s.get("arm") and "RepoDigests" in " ".join(a):
 repo=a[-1].split("@")[0].split(":")[0]
 arch="amd64" if a[-1]==s.get("emulated") else "arm64"
 digest="sha256:"+"4"*64 if a[-1]==s.get("wrong_index") else s["arm"][repo.split("/")[-1]]
 out="linux/"+arch+" "+json.dumps([repo+"@"+digest])
elif a[:2]==["image","inspect"] and s.get("arm") and "--format" in a and a[-2]=="{{.Id}}" and ("/pseudolife-pg" in a[-1] or "@" in a[-1]):out="sha256:cached"
elif a[:1]==["inspect"] and a[-1:]==[PG]:
 if pg is None:code=1;out="error: no such object: "+PG
 elif "-f" in a:
  f=a[a.index("-f")+1]
  # Docker 29 leaves Health out where there is none, and a template that names it fails.
  if "State.Status" in f:
   status=pg.get("status","running");health=pg.get("health","healthy")
   if not health and ".State.Health" in f:code=1;out='template parsing error: map has no entry for key "Health"'
   else:out=pg["Id"]+"|"+status+"|"+(json.dumps({"Status":status,**({"Health":{"Status":health}} if health else {})}) if "json .State" in f else health)
  elif "Config.Env" in f:out=json.dumps(pg["Config"]["Env"])
  elif "Labels" in f:out=json.dumps(pg["Config"]["Labels"])
  else:out=pg["Id"]
 else:out=json.dumps([pg])
elif a[:2]==["exec",PG] and pg is not None and "stat" in a:out=pg.get("owner","999")
elif a[:2]==["exec",PG] and pg is not None and any("pg_controldata" in v for v in a):out=pg.get("identity","7300000000000000001")
elif a[:1]==["pull"] and "/pseudolife-pg:" in a[-1]:
 code=int(bool(s.get("pg_pull_fails")))
 if code==0:s["images"].setdefault(a[-1],"sha256:release-pg")
# The collation facts update compares before moving the bank (issue #2224):
# the running server's and the release image's, the same libraries by
# default; a row that sets pg_image_facts models a release built on others.
elif a[:2]==["exec",PG] and pg is not None and any("GNU_LIBC_VERSION" in v for v in a):out=PG_FACTS
elif a[:1]==["run"] and any("GNU_LIBC_VERSION" in v for v in a) and any("/pseudolife-pg" in v for v in a):out=s.get("pg_image_facts",PG_FACTS)
elif a[:2]==["image","inspect"] and "/pseudolife-pg" in a[-1] and "Config.Env" in " ".join(a):out=json.dumps(["PGDATA=/var/lib/postgresql/18/docker"])
elif a[:1]==["compose"] and "--hash" in a:
 if pg is None:code=1
 else:
  running=pg["Config"]["Labels"]["com.docker.compose.config-hash"]
  out="pseudolife-pg "+(s.get("pg_release_hash") or running if release_files(a) else s.get("pg_files_hash") or running)+"\n"
elif a[:1]==["compose"] and "up" in a and a[-1]=="pseudolife-pg":
 s.setdefault("pg_ups",[]).append("restore" if "--force-recreate" in a else "release")
 # Compose's own progress output, which update captures and never prints.
 out="fixture-compose-up-stdout";sys.stderr.write("fixture-compose-up-stderr\n")
 if "--force-recreate" in a:
  # A put-back the harness interrupts (once), or one that fails.
  if s.pop("pg_restore_slow",None):mark="pg-restore-started";slow=True
  elif s.get("pg_restore_fails"):code=1;sys.stderr.write("fixture-restore-failed\n")
  else:pg["Id"]="pg-restored";pg["health"]="healthy"
 else:
  pg["Id"]="pg-new";pg["health"]=s.get("pg_comes") if s.get("pg_comes") in ("unhealthy","starting") else "healthy"
  # "starting" never turns healthy: the harness interrupts the wait.
  if pg["health"]=="starting":mark="pg-up-requested"
  # The container carries its definition's hash also when it does not start.
  if s.get("pg_hash_always"):pg["Config"]["Labels"]["com.docker.compose.config-hash"]=s["pg_release_hash"]
  if pg["health"]=="healthy":pg["Config"]["Labels"]["com.docker.compose.config-hash"]=s["pg_release_hash"]
# Compose's temporary name for a replacement; this fixture recreates at once.
elif a[:1]==["inspect"] and "_pseudolife-" in a[-1]:code=1;out="Error: No such container"
# The container that keeps the bank's volumes, and the two it learns them from.
elif a[:2]==["container","inspect"]:
 known={PG:pg,"pseudolife-mcp-daemon":s["running"],**s.get("keepers",{})}.get(a[-1])
 if known is None:code=1;out="Error: No such container: "+a[-1]
 else:out=json.dumps([known])
elif a[:1]==["create"] and "keep-volumes" in a[a.index("--name")+1]:
 if s.get("keeper_fails"):code=1;sys.stderr.write("Error response from daemon: fixture refusal\n\nRun 'docker create --help' for more information\n")
 else:
  out=a[a.index("--name")+1]
  mounts=[dict(q.split("=",1) for q in v.split(",") if "=" in q) for f,v in zip(a,a[1:]) if f=="--mount"]
  s.setdefault("keepers",{})[out]={"Id":out,"Name":"/"+out,"Image":a[-2],"State":{"Running":False},
   "Mounts":[{"Type":"volume","Name":m["src"],"Destination":m["dst"]} for m in mounts if "src" in m],
   "HostConfig":{"RestartPolicy":{"Name":a[a.index("--restart")+1]}},
   "Config":{"Labels":dict(v.split("=",1) for f,v in zip(a,a[1:]) if f=="--label")}}
elif a[:1]==["start"] and "keep-volumes" in a[-1]:s["keepers"][a[-1]]["State"]["Running"]=True
elif a[:2]==["rm","--force"] and "keep-volumes" in a[-1]:s.get("keepers",{}).pop(a[-1],None)
elif a[:1]==["ps"] and "label=org.pseudolife.keeps-volumes" in a:out="\n".join(s.get("keepers",{}))
elif a[:1]==["inspect"] and s.get("canonical_missing"):code=1;out="Error: No such container"
elif a[:1]==["inspect"]:
 if "--format" in a: out=s["running"]["Image"]
 elif "-f" in a:
  f=a[a.index("-f")+1]
  if "State.Running" in f:
   if a[-1]=="missing-daemon":code=1;out="No such container"
   else:out=("false" if s["failure"]=="recreated_stopped" else "true") if s.get("deployed") else str(s["running"].get("State",{}).get("Running",True)).lower()
  elif "State.Status" in f:
   out={"recreated_stopped":"exited","recreated_restarting":"restarting"}.get(s["failure"],"running") if s.get("deployed") else "running"
  elif "index .Config.Labels" in f: out=s.get("setup_engine","python")
  elif "Labels" in f: out=json.dumps(s["running"]["Config"]["Labels"])
  elif "Config.Env" in f: out=json.dumps(s["running"]["Config"]["Env"])
  elif "|" in f: out=s["running"]["Image"]+"|"+s["running"]["Config"]["Image"]
  elif f=="{{json .}}":out=json.dumps(s["running"])
  else: out=s["running"]["Id"]
 else: out=json.dumps([s["running"]] if a[-1]!="fixture-pg" else [{"Name":"/"+s.get("pg_name","fixture-pg"),"NetworkSettings":{"Networks":{"fixture":{"Aliases":["pseudolife-pg"],"IPAddress":s.get("pg_address","")}}}}])
elif a[:2]==["image","inspect"] and a[-1] in s.get("orphaned",[]):code=1;out="Error: No such image: "+a[-1]
elif a[:1] in (["run"],["create"]) and any(v in s.get("orphaned",[]) for v in a):
 # The containerd image store: an ID no name refers to any more no longer resolves.
 code=1;out="Error response from daemon: No such image"
elif a[:2]==["image","inspect"] and a[2:] in ([(pg or {}).get("Image")],[s["running"]["Image"]]):
 # Whole, as the container that keeps the volumes asks for the stack's images.
 out=json.dumps([{"Id":a[2],"Config":{"Labels":None}}])
elif a[:2]==["image","inspect"]:
 if "Created" in " ".join(a): out="2026-01-01|"+s["images"].get(a[-1],s["running"]["Image"])
 elif a[-1] in s["images"]: out=s["images"][a[-1]]
 elif s.get("image_inspect_error"): code=1;out="Cannot connect to the Docker daemon at unix:///var/run/docker.sock"
 else: code=1;out="Error response from daemon: No such image: "+a[-1]
elif a[:2]==["image","ls"]: out="\n".join(s["images"]) if s.get("list_images") else ""
elif a[:1]==["port"]:out="127.0.0.1:9876" if a[-1]=="8765/tcp" else "127.0.0.1:5433"
elif a[:2]==["volume","inspect"]:
 if s.get("volume_inspect_failure"):code=1
 else:out=json.dumps(s.get("volume_inspections",{}).get(a[-1],[]))
elif a[:1]==["ps"] and a[-1].startswith("ancestor="): out="other" if a[-1][9:] in s.get("used_images",[]) else ""
elif a[:1]==["ps"]: out=s["running"]["Id"]
elif a[:1]==["pull"]:
 rust="-rust:" in a[-1];archived="@sha256:" in a[-1]
 code=int(bool(s["failure"]=="pull" or rust and s.get("rust_pull_fails")
               or not rust and s.get("python_pull_fails")
               or not rust and not archived and s.get("rust_only_release")))
 if code==0 and (rust or archived):s["images"].setdefault(a[-1],"sha256:replacement")
elif a[:2]==["manifest","inspect"]:
 if "-rust:" in a[-1] and s.get("rust_manifest_denied"):code=1;out="unauthorized: authentication required"
 elif "-rust:" in a[-1]:code=0 if s.get("rust_published") else 1;out="" if s.get("rust_published") else "manifest unknown"
 elif s.get("python_manifest_denied"):code=1;out="unauthorized: authentication required"
 elif s.get("rust_only_release"):code=1;out="manifest unknown"
elif a[:1]==["run"] and any(m in a for m in ("--probe-access","--list-root-owned","--repair-ownership")):
 # The ownership helpers (cli::ownership), answering in hex as the script
 # does: an entry the row made unusable stays so until a repair of its root
 # changes it (only uid 0 entries).
 o=s.setdefault("ownership",{});bad=[e for e in o.get("unusable",[]) if e[1] not in o.get("repaired",[])]
 mode=next(m for m in ("--probe-access","--list-root-owned","--repair-ownership") if m in a)
 roots=a[a.index(mode)+1:];mine=[q for u,q in bad if u=="0" and any(q==r or q.startswith(r+"/") for r in roots)]
 if mode=="--probe-access":code=o.get("probe_code",0);fields=["probe-access","1"]+[f for u,q in bad for f in ("U",u,q)]
 elif mode=="--list-root-owned":code=0;fields=["list-root-owned","1"]+[f for q in mine for f in ("L","0",q)]
 else:
  o.setdefault("repaired",[]).extend(mine);code=o.get("repair_code",0)
  fields=["repair-ownership","1"]+[f for q in mine for f in ("C","0",q)]
 out="".join(f+"\0" for f in fields+["end"]).encode().hex()
elif a[:1]==["run"]:
 if "check-config" in a:
  code=s.get("check_config",0)
  out={3:"unsupported memory.reranker.model_name 'BAAI/bge-reranker-base': the native daemon supports only cross-encoder/ms-marco-MiniLM-L-6-v2; set memory.reranker.model_name to that model, or remove the setting to use it",2:"storage resolution refused: the Rust daemon requires PSEUDOLIFE_MCP_DATABASE_URL"}.get(code,"the native daemon supports the configuration in /data/config.yaml")
 elif "provision" in a:
  code=s.get("provision_exit",int(s["failure"]=="provision"))
  if code and "provision_stderr" in s:
   out="starting model provision (stdout)"
   sys.stderr.write(s["provision_stderr"])
 else:
  schema=s.get("target_schema",58) if "--schema-version" in a else s.get("archive_schema",59) if any("@sha256:" in v for v in a) else 58
  out=str(schema) if "--schema-version" in a else f"SCHEMA_META_VERSION = {schema}\n"
elif a==["info","--format","{{.ID}}"]:out="ENGINE:FIXTURE"
elif a[:1]==["tag"]:
 # The containerd image store: an ID no name refers to any more no longer resolves.
 if a[-2] in s.setdefault("orphaned",[]):code=1;out="Error response from daemon: No such image: "+a[-2]
 else:s["images"][a[-1]]=s["images"].get(a[-2],a[-2])
elif a[:1]==["compose"]:
 if "config" in a and any(not pathlib.Path(a[i+1]).is_file() for i,v in enumerate(a[:-1]) if v=="-f"):
  code=1;out="open docker-compose file: no such file or directory"
 elif "config" in a:
  config=json.loads(json.dumps(s["config"]))
  if s.get("arm") and release_files(a):
   for i,v in enumerate(a[:-1]):
    if v=="-f" and a[i+1].endswith(".json"):
     config["services"]["pseudolife-pg"].update(json.loads(pathlib.Path(a[i+1]).read_text())["services"].get("pseudolife-pg",{}))
  if s.get("relative_mount"):
   directory=pathlib.Path(a[a.index("--project-directory")+1]) if "--project-directory" in a else pathlib.Path(a[a.index("-f")+1]).parent
   config["services"]["pseudolife-daemon"]["volumes"].append({"type":"bind","source":str(directory/"config.yaml"),"target":"/data/config.yaml","read_only":True})
  if models_overlay(s,a):
   # A Rust overlay's model cache, as Compose renders it.
   daemon=config["services"]["pseudolife-daemon"]
   daemon["environment"]["PSEUDOLIFE_DAEMON_MODELS_DIR"]="/models"
   daemon["volumes"].append({"type":"volume","source":"pseudolife_rust_models","target":"/models"})
   config["volumes"]["pseudolife_rust_models"]={"name":"fixture-project_pseudolife_rust_models"}
  out=json.dumps(config)
 elif "ps" in a:
  out="fixture-pg" if a[-1]=="pseudolife-pg" else s["running"]["Id"]
  if s["failure"]=="missing_project_daemon" and a[-1]=="pseudolife-daemon":out=""
  if s["failure"]=="ambiguous_project_daemon" and a[-1]=="pseudolife-daemon":out="first\nsecond"
  if s.get("deployed") and s["failure"]=="recreated_missing" and a[-1]=="pseudolife-daemon":out=""
 elif "build" in a and s["failure"]=="build":code=1
 elif "build" in a:
  # The build moves the candidate's tag; the image it left, if no other
  # name refers to it, is no longer resolvable by ID (containerd store).
  for path in [a[i+1] for i,v in enumerate(a[:-1]) if v=="-f"]:
   try:name=json.loads(pathlib.Path(path).read_text())["services"]["pseudolife-daemon"]["image"]
   except (OSError,ValueError,KeyError):continue
   previous=s["images"].get(name);s["images"][name]="sha256:built-"+str(len(s["calls"]))
   if previous and previous not in s["images"].values():s.setdefault("orphaned",[]).append(previous)
 elif "up" in a:
  code=int(s["failure"]=="up" or bool(s.get("archived_python") and s.get("fail_rust_recreate")))
  if s.get("interrupted_recreate"):
   code=1
   s["canonical_missing"]=s["interrupted_recreate"]=="removed"
  if code==0:
   s["deployed"]=True
   built=""
   overlays=[a[i+1] for i,v in enumerate(a[:-1]) if v=="-f"]
   for path in overlays:
    try:
     service=json.loads(pathlib.Path(path).read_text())["services"]["pseudolife-daemon"]
     if "labels" in service:s["running"]["Config"]["Labels"]={**(s["running"]["Config"]["Labels"] or {}),**service["labels"]}
     if service.get("labels",{}).get("org.pseudolife.release")=="0.23.1":
      s["archived_python"]=True
      s["running"]["Config"]["Image"]=service["image"]
     elif service.get("labels",{}).get("org.pseudolife.engine")=="rust":s["archived_python"]=False
     built=s["images"].get(service.get("image"),"")
     if service.get("labels",{}).get("org.pseudolife.engine")=="python" and not s.get("import_stuck"):s["imported"]=True
    except (OSError,ValueError,KeyError):pass
   s["running"]["Image"]=built if built.startswith("sha256:built-") else "sha256:replacement"
   # A Rust overlay's model directory and volume, as the recreated container
   # has them: the checkout overlay always, the release one under models_overlay.
   env=[e for e in s["running"]["Config"]["Env"] if not e.startswith("PSEUDOLIFE_DAEMON_MODELS_DIR=")]
   mounts=[m for m in s["running"]["Mounts"] if m.get("Destination")!="/models"]
   if models_overlay(s,overlays):
    env.append("PSEUDOLIFE_DAEMON_MODELS_DIR=/models")
    mounts.append({"Type":"volume","Name":"fixture-project_pseudolife_rust_models","Destination":"/models","RW":True})
   s["running"]["Config"]["Env"]=env;s["running"]["Mounts"]=mounts
   s["running"]["Id"]=s.get("replacement_id",s["running"]["Id"])
elif a[:1]==["exec"] and a[-1]=="/data/last-backup.json":out=s.get("last_backup","")
elif a[:1]==["exec"]:
 if "df" in a: out="Filesystem 1024-blocks Used Available Capacity Mounted on\n"+("overlay 99999999 1 1 99% /" if s.get("low_disk") else "overlay 99999999 1 99999998 1% /")
 elif "--host-state" in a or "pseudolife_memory.maintainer_setup" in a:
  out=s.get("setup_reply",json.dumps({"problem":None,"keys":[{"state":"active"}]}))
 elif "psql" in a:
  if "cms_counters" in a[-1]:out="f" if s.get("counters_missing") or s["failure"] in ("pending_import", "old_schema") and not s.get("imported") else "t"
  elif "reference_chroma_import" in a[-1]:out="done" if s.get("chroma_imported") or s.get("imported") and not s.get("chroma_stuck") else ""
  else:out="56" if s["failure"]=="old_schema" and not s.get("imported") and not s.get("archived_python") else "unreadable" if s["failure"]=="unreadable_schema" else str(59 if s.get("archived_python") else s.get("running_schema",58))
 elif any("/data/chromadb/chroma.sqlite3" in v for v in a):
  if s.get("probe_failed"):code=1
  elif s.get("chroma_inaccessible"):out="inaccessible" if any("printf inaccessible" in v for v in a) else "absent"
  else:out="present" if s.get("chroma_pending") else "absent"
 elif any("test ! -e /data/memory_state/weights.pt" in v for v in a):code=int(s["failure"] in ("pending_import","imported_weights") and not s.get("imported"))
 elif any("test -e /data/memory_state/weights.pt" in v for v in a):out="present" if s["failure"] in ("pending_import","imported_weights") and not s.get("imported") else "absent"
 elif any("pg_dump" in v for v in a):code=int(s["failure"]=="backup")
 elif any("tar czf" in v for v in a):code=int(s["failure"]=="missing_state")
elif a[:1]==["cp"]:
 target=pathlib.Path(a[-1]);target.parent.mkdir(parents=True,exist_ok=True)
 if ".sql.gz" in a[-2]:target.write_bytes(gzip.compress(b"COPY x FROM stdin;\n\\.\n"+(b"" if s["failure"]=="incomplete" else b"-- PostgreSQL database dump complete\n")))
 else:
  with tarfile.open(target,"w:gz") as tar:
   member=tarfile.TarInfo("config.yaml");member.size=2;tar.addfile(member,io.BytesIO(b"{}"))
save(p,s)
if mark:p.with_name(mark).touch()
if slow:time.sleep(60);raise SystemExit(1)
if code and "inspect" in a[:2] and a[0]!="manifest":
 # A failed inspect answers `[]` on stdout, or an empty line with a format,
 # whether the object or the engine is missing; the reason is on stderr.
 sys.stderr.write(out+"\n");out="" if "-f" in a or "--format" in a else "[]"
# The helpers' NUL-framed answers carry no trailing newline, as Docker relays them.
sys.stdout.write(out if out.endswith("\0") else out+"\n")
raise SystemExit(code)
'''


BACKUP = SAVE + r'''
import gzip,io,json,os,pathlib,sys,tarfile,time
p=pathlib.Path(os.environ["UPDATE_FIXTURE_STATE"]);s=json.loads(p.read_text());s["calls"].append(["fixture-backup",*sys.argv[1:]])
# The script's record of the last backup, which it copies into the daemon.
if s.get("script_records"):
 s["last_backup"]=json.dumps({"dump":"x","created_at":time.strftime("%Y-%m-%dT%H:%M:%SZ",time.gmtime()),"rotation":"ok","tables":{}})
save(p,s)
if s["failure"]=="backup":raise SystemExit(1)
a=sys.argv[1:];flag="-OutDir" if "-OutDir" in a else "--out-dir"
directory=pathlib.Path(a[a.index(flag)+1]) if flag in a else pathlib.Path(os.environ["UPDATE_FIXTURE_BACKUPS"])
directory.mkdir(parents=True,exist_ok=True)
(directory/"pseudolife_memory-20260101-000001.sql.gz").write_bytes(gzip.compress(b"-- PostgreSQL database dump complete\n"))
if s["failure"] not in ("incomplete", "missing_state"):
 with tarfile.open(directory/"pseudolife_state-20260101-000001.tgz","w:gz") as tar:
  member=tarfile.TarInfo("config.yaml");member.size=2;tar.addfile(member,io.BytesIO(b"{}"))
'''


def _program(path, script):
    source = path.with_suffix(".py")
    source.write_text(script, encoding="utf-8")
    if os.name == "nt":
        # A cmd trampoline would interpret Docker's Go-template pipe as a
        # shell pipeline. Use pip's already-built console launcher, so argv
        # reaches the fixture byte for byte without compiling anything.
        import zipfile
        try:
            from pip._vendor.distlib.scripts import ScriptMaker
        except ModuleNotFoundError:
            # uv-created oracle environments can omit pip. CPython's bundled
            # ensurepip wheel supplies the same launcher without installing it
            # or mutating the shared interpreter environment.
            import ensurepip
            import struct
            import sysconfig
            wheels = sorted((Path(ensurepip.__file__).parent / "_bundled").glob("pip-*.whl"))
            if not wheels:
                raise RuntimeError("Windows Docker fixture needs pip or CPython's bundled ensurepip wheel") from None
            bits = "64" if struct.calcsize("P") == 8 else "32"
            suffix = "-arm" if sysconfig.get_platform() == "win-arm64" else ""
            with zipfile.ZipFile(wheels[-1]) as bundle:
                launcher = bundle.read(f"pip/_vendor/distlib/t{bits}{suffix}.exe")
        else:
            launcher = ScriptMaker(None, None)._get_launcher("t")
        payload = io.BytesIO()
        with zipfile.ZipFile(payload, "w") as archive:
            archive.writestr("__main__.py", f"import runpy\nrunpy.run_path({str(source)!r},run_name='__main__')\n")
        path = path.with_suffix(".exe")
        path.write_bytes(launcher + f'#!"{sys.executable}"\n'.encode() + payload.getvalue())
    else:
        import shlex
        path.write_text(f"#!/bin/sh\nexec {shlex.quote(sys.executable)} {shlex.quote(str(source))} \"$@\"\n")
        path.chmod(0o755)
    return path


@contextmanager
def host(tmp_path, failure="", mode="release", python_build=True, arm=False):
    """``python_build`` models a checkout from before the Python daemon image
    retired (30 November 2026): it still has ops/Dockerfile.daemon and its
    Compose configuration builds the daemon. Only such a checkout can deploy
    or switch to the Python engine; without it both are refused."""
    home = tmp_path / "home"
    ops = home / "checkout/ops"
    ops.mkdir(parents=True)
    for name in FILES:
        (ops / name).write_text("services:\n  pseudolife-daemon:\n    image: pseudolife-daemon:0.21.0\n")
    if arm:
        (ops / "docker-compose.yml").write_text("""
services:
  pseudolife-daemon:
    image: pseudolife-daemon:0.21.0
    volumes: [state:/data]
    environment:
      PSEUDOLIFE_MCP_TOKEN: ${PSEUDOLIFE_MCP_TOKEN:-}
      PSEUDOLIFE_MCP_TOKENS: ${PSEUDOLIFE_MCP_TOKENS:-}
      PSEUDOLIFE_MCP_TIER_MAP: ${PSEUDOLIFE_MCP_TIER_MAP:-}
      PSEUDOLIFE_MCP_TOOLSET: ${PSEUDOLIFE_MCP_TOOLSET:-}
  pseudolife-pg:
    image: pseudolife-pg:18
    volumes: [pg:/var/lib/postgresql]
volumes:
  state: {name: fixture-state}
  pg: {name: fixture-pg}
""")
        (ops / "docker-compose.ghcr.yml").write_text(
            "services:\n  pseudolife-pg:\n    image: ghcr.io/pseudogiant-xr/pseudolife-pg:18-0.21.1\n")
    if python_build:
        (ops / "Dockerfile.daemon").write_text("FROM scratch\n")
    (ops / ".env").write_text("PSEUDOLIFE_MCP_TOKEN=fixture-bearer\n")
    repo = ops.parent
    # The checkout's release version is its native client crate's; the
    # frozen Python updater these cases also run still knows a checkout by
    # pyproject.toml, so both carry the version, as every checkout does
    # while the wheel is published.
    (repo / "pyproject.toml").write_text('[project]\nversion = "0.21.1"\n')
    (repo / "rust/shim").mkdir(parents=True)
    (repo / "rust/shim/Cargo.toml").write_text('[package]\nname = "pseudolife-stdio"\nversion = "0.21.1"\n')
    plan = repo / CHECKOUT_SCHEMA_PLAN
    plan.parent.mkdir(parents=True)
    plan.write_text(json.dumps({"schema_version": 58}), encoding="utf-8")
    programs = home / "programs"
    programs.mkdir()
    docker = _program(programs / "docker", DOCKER)
    if os.name != "nt":
        # PowerShell can live outside Bash's directory on POSIX runners.
        # Expose only the needed interpreter, keeping Docker isolated.
        bash = shutil.which("bash")
        assert bash, "checkout backup fixture requires Bash"
        (programs / "bash").symlink_to(Path(bash).resolve())
    _program(programs / "git", 'import sys\nprint("a"*40 if "rev-parse" in sys.argv else "")\n')
    backup = programs / "backup.py"
    backup.write_text(BACKUP)
    if os.name == "nt":
        (ops / "backup.ps1").write_text(f"& '{sys.executable.replace(chr(39),chr(39)*2)}' '{str(backup).replace(chr(39),chr(39)*2)}' @args\nexit $LASTEXITCODE\n")
    else:
        import shlex
        (ops / "backup.sh").write_text(f"#!/bin/sh\nexec {shlex.quote(sys.executable)} {shlex.quote(str(backup))} \"$@\"\n")
    state_path = home / "fixture-state.json"
    # The release publishes its Rust image: the Python daemon is retired, so
    # a release update moves this Python host to Rust (a case that models an
    # unpublished image sets rust_published False).
    state = {"calls": [], "deployed": False, "failure": failure, "images": {"pseudolife-daemon:0.21.0": "sha256:validated"},
             "rust_published": True,
             "volume_inspections": {"fixture-state": [{"Name": "fixture-state"}]},
             "running": {"Id": "fixture-daemon", "Name": "/pseudolife-mcp-daemon", "Image": "sha256:validated", "State": {"Running": True},
                         "NetworkSettings": {"Networks": {"fixture": {"Aliases": ["pseudolife-pg"]}}},
                         "Mounts": [{"Destination": "/data", "Name": "fixture-state", "Type": "volume", "RW": True}],
                         "Config": {"Image": "pseudolife-daemon:0.21.0", "Labels": None,
                                    "Env": ["PSEUDOLIFE_MCP_DATABASE_URL=postgresql://fixture:fixture@pseudolife-pg:5432/fixture",
                                            "PSEUDOLIFE_MCP_TOKEN=fixture-bearer"]}}}

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_CONNECT(self):
            # The unknown-target test uses this local proxy for GitHub discovery.
            (home / "release-discovery-refused").touch()
            self.send_error(503)

        def do_GET(self):
            current = json.loads(state_path.read_text())
            if self.path.startswith("/native/"):
                # PSEUDOLIFE_NATIVE_ARCHIVE_URL: a newer release's client
                # (_newer_release), each request logged.
                name = self.path.rsplit("/", 1)[-1]
                with (home / "native-requests.log").open("a", encoding="utf-8") as log:
                    log.write(name + "\n")
                # A download the harness interrupts.
                while json.loads(state_path.read_text() or "{}").get("native_hold"):
                    time.sleep(0.05)
                served = current.get("native", {}).get(name)
                if served is None:
                    self.send_response(404)
                    self.end_headers()
                    return
                body = Path(served).read_bytes()
                self.send_response(200)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
                return
            if (self.path.endswith("SHA256SUMS") and current.get("missing_sums")) or (self.path.endswith(".tar.gz") and current.get("missing_bundle")):
                self.send_response(404)
                self.end_headers()
                return
            if self.path.endswith("RELEASE-READY.json") and current.get("arm"):
                body = json.dumps({"version": self.path.split("/")[-2][1:], "commit": "3" * 40,
                                   "platforms": ["linux/amd64", "linux/arm64"], "images": current["arm"]}).encode()
            elif self.path.endswith("SHA256SUMS"):
                body = b"" if current.get("missing_checksum") else f"{hashlib.sha256(asset).hexdigest()}  pseudolife-compose-{self.path.split(chr(47))[-2][1:]}.tar.gz\n".encode()
            elif self.path.endswith(".tar.gz"):
                body = asset
            elif self.path.startswith("/releases/tags/"):
                if current.get("missing_release"):
                    self.send_response(404)
                    self.end_headers()
                    return
                body = json.dumps({"tag_name": self.path.rsplit("/", 1)[-1], "draft": False}).encode()
            elif self.path == "/health":
                if current.get("health_offline") or current.get("archived_python") and current.get("bridge_health_offline"):
                    self.send_response(503)
                    self.end_headers()
                    return
                deployed = current["deployed"]
                bridge_wait = current.get("archived_python") and current.get("wait_for_bridge")
                waiting = bridge_wait or deployed and not current.get("archived_python") and current.get("wait_for_rust")
                if bridge_wait:
                    (home / "bridge-health-requested").touch()
                if deployed and not current.get("archived_python") and current.get("wait_for_rust"):
                    (home / "rust-health-requested").touch()
                body = json.dumps({"status": "starting" if waiting else "error" if deployed and failure == "health" or not deployed and failure == "stopped" or not deployed and current.get("daemon_down") or not deployed and current.get("daemon_down_on_new_pg") and (current.get("postgres") or {}).get("Id") in ("pg-new", *(("pg-restored",) if current.get("daemon_down_after_put_back") else ())) else "ok",
                                   "version": "wrong" if deployed and failure == "version" else "0.23.1" if current.get("archived_python") else current.get("answers", {}).get(current["running"]["Id"]) or current.get("target_version", "0.21.1") if deployed else current.get("running_version", "0.21.0"),
                                   "schema": (59 if failure == "schema" or current.get("archived_python") else current.get("target_schema", 58)) if deployed else current.get("running_schema", 58),
                                   "auth": True, "persist_errors": 0,
                                   "updates": {"unattended_daemon": not current.get("unattended_daemon_off")}}).encode()
            else:
                valid = self.headers.get("Authorization") == "Bearer fixture-bearer"
                if not valid or current["deployed"] and failure == "read":
                    self.send_response(401)
                    self.end_headers()
                    return
                body = b'{"entries":[]}'
            self.send_response(200)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_POST(self):
            request = self.rfile.read(int(self.headers.get("Content-Length", "0")))
            current = json.loads(state_path.read_text())
            if self.path == "/api/coordination/register":
                payload = {"agent_id": "fixture-address", "credential": "fixture-key"}
            elif self.path == "/api/coordination/agents":
                # Backup completion brings a peer onto the board. Only the
                # callback inside deploy_release can observe this transition.
                # board_peer_after_pg: the peer arrives once PostgreSQL was
                # recreated, so only the re-read before the daemon sees it.
                arrival = (lambda a: a[:1] == ["compose"] and "up" in a and a[-1] == "pseudolife-pg") \
                    if current.get("board_peer_after_pg") else (lambda a: a[:1] == ["fixture-backup"])
                active = not current.get("no_board_peer") and any(arrival(a) for a in current["calls"])
                payload = {"agents": [{"agent_id": "fixture-peer", "task": "working"}] if active else []}
            elif self.path == "/api/daemon-notice":
                with state_path.with_name("notices.jsonl").open("a", encoding="utf-8") as notices:
                    notices.write(json.dumps(json.loads(request)["text"]) + "\n")
                payload = {"recipients": 1}
            else:
                payload = {"recipients": 1}
            body = json.dumps(payload).encode()
            self.send_response(200)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    url = f"http://127.0.0.1:{server.server_port}"
    state["config"] = {"name": "fixture-project", "services": {SERVICE: {"environment": {"PSEUDOLIFE_MCP_TOKEN": "fixture-bearer",
                             "PSEUDOLIFE_MCP_DATABASE_URL": state["running"]["Config"]["Env"][0].split("=", 1)[1]},
                             "volumes": [{"type": "volume", "source": "state", "target": "/data"}],
                             "ports": [{"target": 8765, "published": str(server.server_port), "host_ip": "127.0.0.1"}]},
                             "pseudolife-pg": {"environment": {"POSTGRES_USER": "fixture", "POSTGRES_DB": "fixture"}}},
                       "volumes": {"state": {"name": "fixture-state"}}}
    if python_build:
        state["config"]["services"][SERVICE]["build"] = {"context": str(repo), "dockerfile": "ops/Dockerfile.daemon"}
    # Use actual labels for release discovery; null-label behavior is covered
    # by engine mode, where project discovery identifies the container.
    if mode in ("release", "checkout"):
        state["running"]["Config"]["Labels"] = {"com.docker.compose.project": "fixture-project", "com.docker.compose.service": SERVICE,
                    "com.docker.compose.project.config_files": str(ops / "docker-compose.yml"),
                    "com.docker.compose.project.working_dir": str(ops), "com.docker.compose.project.environment_file": str(ops / ".env")}
    state["postgres"] = {"Id": "pg-old", "Image": "sha256:pg-old",
                         "Mounts": [{"Type": "volume", "Name": "fixture-pgdata", "Destination": "/var/lib/postgresql"}],
                         "Config": {"Env": ["PGDATA=/var/lib/postgresql/18/docker", "PG_MAJOR=18"],
                                    "Labels": {"com.docker.compose.project": "fixture-project",
                                               "com.docker.compose.service": "pseudolife-pg",
                                               "com.docker.compose.project.config_files": str(ops / "docker-compose.yml"),
                                               "com.docker.compose.project.working_dir": str(ops),
                                               "com.docker.compose.config-hash": "a" * 16}}}
    state_path.write_text(json.dumps(state))
    # Consume exactly the producer's bundle, including Dockerfile.extractor.
    # A hand-built five-file tar missed the sixth release asset in review.
    from rust.ci import release_assets
    assets = home / "release-assets"
    stub = home / "asset-binary"
    stub.write_bytes(b"fixture native asset")
    for target in release_assets.TARGETS:
        release_assets.package(stub, "0.21.1", target, assets)
    release_assets.assemble(repo, "0.21.1", assets)
    asset = (assets / "pseudolife-compose-0.21.1.tar.gz").read_bytes()
    env = {k: os.environ[k] for k in ("SYSTEMROOT", "WINDIR", "COMSPEC", "PATHEXT", "TEMP", "TMP") if k in os.environ}
    shell_dir = str(Path(shutil.which("pwsh") or sys.executable).parent)
    env.update(HOME=str(home), USERPROFILE=str(home), LOCALAPPDATA=str(home / "local"),
               PATH=str(programs) + os.pathsep + shell_dir, PYTHONPATH=str(ROOT), PYTHONUTF8="1",
               PSEUDOLIFE_DOCKER=str(docker), PSEUDOLIFE_MCP_DATA_DIR=str(home / "data"),
               PSEUDOLIFE_MCP_DAEMON_URL=url, PSEUDOLIFE_RELEASE_BASE_URL=url,
               PSEUDOLIFE_RELEASE_API_BASE_URL=url + "/releases/tags",
               PSEUDOLIFE_NATIVE_ARCHIVE_URL=url + "/native",
               PSEUDOLIFE_SHIM_RUNTIMES=str(home / "runtimes"),
               PSEUDOLIFE_SHIM_LAUNCHER=str(home / ("launcher.exe" if os.name == "nt" else "launcher")),
               # The container that keeps the volumes has its own test.
               PSEUDOLIFE_KEEP_VOLUMES="off",
               # A real scheduler is no part of the fixture.
               PSEUDOLIFE_BACKUP_JOB="off",
               UPDATE_FIXTURE_STATE=str(state_path), UPDATE_FIXTURE_BACKUPS=str(repo / "data/backups"))
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        yield repo, env, state_path
        _nothing_private_in_the_record(env)
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=5)


def update_record(env):
    """The record of this Docker's last update run, or None."""
    found = list((Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "update-engine").glob("update-run-*.json"))
    assert len(found) <= 1, found
    return json.loads(found[0].read_text(encoding="utf-8")) if found else None


def way_back_text(env):
    """The record's copy of the way back for people, or None."""
    found = list((Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "update-engine").glob("way-back-*.txt"))
    assert len(found) <= 1, found
    return found[0].read_text(encoding="utf-8") if found else None


def _strings(value):
    if isinstance(value, dict):
        for key, item in value.items():
            yield key
            yield from _strings(item)
    elif isinstance(value, list):
        for item in value:
            yield from _strings(item)
    elif isinstance(value, str):
        yield value


def _nothing_private_in_the_record(env):
    """After every case: no secret in the record, and no folder or address in
    the part that may be shown to people."""
    try:
        record = update_record(env)
    except ValueError:
        return  # a case that damages the file itself
    if record is None or record.get("format") != 1:
        return
    secrets = ("fixture-bearer", "fixture:fixture@")
    for text in [*_strings(record), way_back_text(env) or ""]:
        assert not any(secret in text for secret in secrets), text
    home = env["HOME"]
    for text in _strings(record["run"]):
        assert not any(private in text for private in (home, home.replace("\\", "/"), "://127.0.0.1")), text


# Since the Python freeze (14 November 2026) the transaction cases run the
# native CLI only: their python-oracle cases ran the frozen Python updater
# under the same assertions, so they could fail only on frozen code. The
# ``native`` parameter is kept so each case still reads as it did. The native
# updater following a host the Python updater left, the upgrade every existing
# user makes, runs from the captured host state
# (test_native_updater_follows_*).
def run_arm(repo, env, native, args):
    return subprocess.run([native, "update", *args], env=env, cwd=repo,
                          capture_output=True, text=True, timeout=60)


def stages(state):
    result = []
    for args in state["calls"]:
        if args[:1] == ["pull"]:
            result.append("pull")
        elif args[:1] == ["fixture-backup"] or args[:1] == ["exec"] and any("pg_dump" in s for s in args):
            result.append("backup")
        elif args[:1] == ["tag"]:
            result.append("tag")
        elif args[:1] == ["compose"] and "build" in args:
            result.append("build")
        elif args[:1] == ["compose"] and "up" in args:
            result.append("up")
    return result


def _postgres_differs(state, comes="healthy"):
    """The release's PostgreSQL definition differs from the running
    container's: the release's image, run as the postgres account on the same
    bank volume (``comes`` "unhealthy" models a definition that cannot start,
    "starting" one whose health wait never ends)."""
    state["pg_release_hash"] = "b" * 16
    state["pg_comes"] = comes
    # The files the running container came from hash as its label does, also
    # after a recreate changes the label (Compose hashes files, not containers).
    state.setdefault("pg_files_hash", state["postgres"]["Config"]["Labels"]["com.docker.compose.config-hash"])
    state["config"]["services"]["pseudolife-pg"].update(
        image="ghcr.io/pseudogiant-xr/pseudolife-pg:18", user="999:999",
        volumes=[{"type": "volume", "source": "pgdata", "target": "/var/lib/postgresql"}])
    state["config"]["volumes"]["pgdata"] = {"name": "fixture-pgdata"}


def pg_stages(state):
    """The ordered backup, PostgreSQL and daemon mutations of a run."""
    result = []
    for args in state["calls"]:
        if args[:1] == ["fixture-backup"] or args[:1] == ["exec"] and any("pg_dump" in s for s in args):
            result.append("backup")
        elif args[:1] == ["compose"] and "up" in args:
            result.append("pg-" + ("restore" if "--force-recreate" in args else "up") if args[-1] == "pseudolife-pg" else "daemon-up")
        elif args[:1] == ["pull"]:
            result.append("pg-pull" if "/pseudolife-pg:" in args[-1] else "pull")
        elif args[:1] == ["tag"]:
            result.append("pg-tag" if "/pseudolife-pg:" in args[-1] else "tag")
    return result


def _labels(state_path):
    return json.loads(state_path.read_text())["running"]["Config"]["Labels"]


def _accepted(env):
    return Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "update-engine/docker-compose.release-accepted.json"


def _rust_host(state, env, activation="fixture"):
    """An accepted release-mode Rust host. A release update keeps only Rust
    (the Python daemon is retired, maintainer 27 November 2026), so rows about
    update machinery rather than the engine start from one."""
    labels = {"org.pseudolife.engine": "rust", "org.pseudolife.activation": activation,
              "org.pseudolife.release": "0.21.0"}
    state["running"]["Config"]["Labels"].update(labels)
    accepted = _accepted(env)
    accepted.parent.mkdir(parents=True, exist_ok=True)
    accepted.write_text(json.dumps({"services": {SERVICE: {"labels": labels}}}))
