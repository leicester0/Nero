#!/usr/bin/env python3
"""PRIVATE SOURCE-ONLY DRAFT. First authorized disposable public CI run only.
No worker/runtime/credentials/deployment; fails closed if preflight unavailable.
"""
import errno,fcntl,selectors,hashlib,json,os,pathlib,re,resource,shutil,signal,socket,stat,subprocess,sys,tarfile,time,tomllib,urllib.request,urllib.error,uuid
P=pathlib.Path
BASE="bd5506babd61a16ce80afc218b1823b9bda79d4e"
PLATFORM_TREE="537c0f2173199cc00a833d8e87eabef79034baa8"
LOCK_SHA="691313d350242e4a108e13237a3e57c10804e9e7a85e0141d6a685641d508fb6"
TOOLCHAIN_VERSION="1.101.0-x86_64-unknown-linux-gnu"
PINS={"rustc":"f7e796f38a878f4be6f05a8cea03f77e5eee535c0a0746589d6f93d1a534526b","cargo":"94932ba64f36893d35c9045b92e0e2412dd99f2d088af9398e5e44bbb347278b","rustdoc":"d58896be01c8a25d27dfa8968cc04100b2f6051b3c70ec28d6b50f13ca59e088"}
NS=("user","mnt","pid","net","ipc","uts")
MIN_FREE=650*1024**2; MIN_RAM=1024**3
HOST_START_FREE=9*1024**3; TARGET_START_FREE=7*1024**3
LOG_CAP=16*1024**2
TESTS=(
"api::bots::held_engine_boundary_tests::actual_create_keeps_defaults_aliases_and_original_installation_checks",
"api::bots::held_engine_boundary_tests::actual_create_native_or_stale_default_is_refused_before_any_install_check",
"api::bots::held_engine_boundary_tests::actual_update_keeps_original_scope_and_never_falls_back_from_native",
"runner::held_engine_dispatch_boundary_tests::real_runner_recognition_retains_every_legacy_engine_and_refuses_native",
"hub::import::held_native_import_tests::actual_hub_import_rejects_native_batch_before_rows_or_events_and_keeps_legacy",
"bot_making::held_native_bot_making_tests::actual_bot_making_choice_refuses_native_before_asks_first_inheritance",
"fallback_chain::tests::held_native_route_refuses_origin_malformed_or_any_explicit_target_without_normalizing",
"fallback_chain::tests::native_reservation_is_a_distinct_next_result_not_an_unavailable_message",
"turn_trouble::tests::recovery_admission_keeps_ordinary_error_cut_and_certificate_guidance_but_native_is_terminal",
"turn_trouble::tests::late_native_reservation_in_fallback_is_terminal_but_generic_keeps_combined_error",
"turn_trouble::tests::actual_thrashing_renewal_transition_runs_only_for_verified_scope",
)
CHANGED={
"platform/crates/server/src/api/bots.rs","platform/crates/server/src/bot_making.rs","platform/crates/server/src/fallback_chain.rs","platform/crates/server/src/hub/import.rs","platform/crates/server/src/leafbot.rs","platform/crates/server/src/runner.rs","platform/crates/server/src/runner_agent.rs","platform/crates/server/src/turn_trouble.rs",
".github/workflows/native-server-acceptance.yml",".github/ci/native-server-acceptance.py",
}
IMAGE_DIGEST="sha256:abe11595426b8dab9c19607bab211e597f898c29148de8fd81921b05f866cc9e"
IMAGE="docker.io/library/rust@"+IMAGE_DIGEST
REGISTRY="https://registry-1.docker.io/v2/library/rust"
TOOL="/usr/local/rustup/toolchains/"+TOOLCHAIN_VERSION+"/bin"
BASE_ENV={"PATH":TOOL+":/usr/bin:/bin","HOME":"/private-home","TMPDIR":"/tmp","LC_ALL":"C","RUST_MIN_STACK":"8388608"}
CARGO_ENV=dict(BASE_ENV,CARGO_HOME="/cargo",CARGO_TARGET_DIR="/target",RUSTC=TOOL+"/rustc",RUSTDOC=TOOL+"/rustdoc",CARGO_NET_OFFLINE="true",CARGO_INCREMENTAL="0",CARGO_PROFILE_DEV_DEBUG="0",CARGO_PROFILE_TEST_DEBUG="0",CARGO_BUILD_JOBS="1",CARGO_TERM_COLOR="never",RUST_TEST_THREADS="1",CC="/usr/bin/gcc-14",CXX="/usr/bin/g++-14",CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER="/usr/bin/gcc-14")

# Diagnostics only: safe fixed phase codes, not runtime proof or new authority.
STAGES=frozenset(('ENTRY', 'HOST_IDENTITY', 'HOST_RESOURCES', 'SOURCE_GIT_PARENT_TREE', 'SOURCE_GIT_DIFF', 'SOURCE_ARCHIVE', 'SOURCE_ARCHIVE_IDENTITY', 'SOURCE_LOCK', 'SOURCE_CARGO_CONFIG', 'REGISTRY_TOKEN_FETCH', 'REGISTRY_TOKEN_PARSE', 'REGISTRY_MANIFEST_FETCH', 'REGISTRY_MANIFEST_DIGEST', 'REGISTRY_MANIFEST_SCHEMA', 'REGISTRY_CONFIG_FETCH', 'REGISTRY_CONFIG_REDIRECT_POLICY', 'REGISTRY_CONFIG_CDN_FETCH', 'REGISTRY_CONFIG_DIGEST', 'REGISTRY_CONFIG_IDENTITY', 'REGISTRY_VERIFIED', 'DOCKER_CONTROLLER', 'DOCKER_ROOT_CAPACITY', 'DOCKER_IMAGE_PULL', 'DOCKER_IMAGE_INSPECT', 'DOCKER_PRIVATE_SETUP', 'DOCKER_PREFLIGHT', 'CARGO_FETCH', 'CARGO_CACHE', 'CARGO_BUILD', 'LINKED_ARTIFACT', 'LINKED_ELF', 'TEST_INVENTORY', 'TEST_EXECUTE', 'POST_TEST_PROOF', 'COMPLETE'))
CURRENT_STAGE="ENTRY"
def stage(code):
    global CURRENT_STAGE
    if code not in STAGES:raise RuntimeError("invalid diagnostic stage")
    CURRENT_STAGE=code
    print("ACCEPTANCE_STAGE",code,flush=True)

def failure_summary(exc,code):
    # No str(exc), repr(exc), traceback, response/error body, URL, header,
    # token, path, configuration value or arbitrary exception class name.
    allowed={urllib.error.HTTPError:"HTTP_ERROR",urllib.error.URLError:"URL_ERROR",PermissionError:"PERMISSION",FileNotFoundError:"NOT_FOUND",TimeoutError:"TIMEOUT",subprocess.TimeoutExpired:"SUBPROCESS_TIMEOUT",subprocess.CalledProcessError:"SUBPROCESS_EXIT",RuntimeError:"GUARD_OR_RUNTIME",ValueError:"VALUE_ERROR",json.JSONDecodeError:"JSON_DECODE",UnicodeDecodeError:"UNICODE_DECODE",OSError:"OS_ERROR",KeyError:"KEY_ERROR",TypeError:"TYPE_ERROR",tarfile.TarError:"ARCHIVE_ERROR",tarfile.ReadError:"ARCHIVE_READ",tarfile.FilterError:"ARCHIVE_FILTER"}
    reason=allowed.get(type(exc),"OTHER")
    suffix=""
    if type(exc) is urllib.error.HTTPError and type(exc.code) is int and 100<=exc.code<=599:
        suffix=" HTTP_STATUS="+str(exc.code)
    return "ACCEPTANCE_FAILURE stage="+(code if code in STAGES else "ENTRY")+" class="+reason+suffix

def require(ok,msg):
    if not ok: raise RuntimeError(msg)
def sha(p):
    with p.open("rb") as f:return hashlib.file_digest(f,"sha256").hexdigest()
def digest(raw):return "sha256:"+hashlib.sha256(raw).hexdigest()
def free(p):return shutil.disk_usage(p).free
def avail_ram():return int(next(x.split()[1] for x in P("/proc/meminfo").read_text().splitlines() if x.startswith("MemAvailable:")))*1024
def mkdir(p):
    p.mkdir(mode=0o700);require(p.resolve()==p and stat.S_IMODE(p.stat().st_mode)==0o700,"private directory invalid")
def manifest(root):
    out={}
    for p in sorted(root.rglob("*")):
        require(not p.is_symlink() and (p.is_dir() or p.is_file()),"unexpected source object")
        if p.is_file():out[str(p.relative_to(root))]=(p.stat().st_size,sha(p),stat.S_IMODE(p.stat().st_mode))
    return out

def public_config_redirect(location):
    # Docker Hub's official config/blob CDN hosts, exact HTTPS only. Do not
    # retain registry authorization or accept arbitrary ports/userinfo/hosts.
    from urllib.parse import urlsplit
    require(type(location) is str and 0<len(location)<=16384 and location.startswith("https://") and all(0x21<=ord(c)<=0x7e for c in location) and "#" not in location and "\\" not in location,"unexpected public config CDN")
    parsed=urlsplit(location)
    hosts={"production.cloudflare.docker.com","production.cloudfront.docker.com"}
    require(parsed.scheme=="https" and parsed.netloc in hosts and parsed.hostname==parsed.netloc and parsed.username is None and parsed.password is None and parsed.port is None and not parsed.fragment and parsed.path.startswith("/") and not parsed.path.startswith("//"),"unexpected public config CDN")
    # Fresh unauthenticated request, no inherited bearer or cookie. The
    # existing NoRedirect opener rejects any second redirect; caller still
    # verifies exact pinned config digest and metadata before image pull.
    return urllib.request.Request(location)

def public_manifest():
    # Anonymous public pull-scope token in memory only. Never persist or log.
    # Disallow redirects carrying bearer token; config CDN allowed without auth
    # only for exact reviewed host and content-addressed hash.
    class NoRedirect(urllib.request.HTTPRedirectHandler):
        def redirect_request(self,*args,**kwargs):return None
    opener=urllib.request.build_opener(NoRedirect(),urllib.request.ProxyHandler({}))
    def get(url,headers,limit,config=False):
        try:r=opener.open(urllib.request.Request(url,headers=headers),timeout=15)
        except urllib.error.HTTPError as e:
            if not config or e.code not in (302,303,307,308):raise
            stage("REGISTRY_CONFIG_REDIRECT_POLICY")
            locations=e.headers.get_all("Location",[]) if e.headers is not None else []
            require(len(locations)==1,"unexpected public config CDN location count")
            request=public_config_redirect(locations[0])
            stage("REGISTRY_CONFIG_CDN_FETCH")
            r=opener.open(request,timeout=15)
        with r:
            data=r.read(limit+1);require(len(data)<=limit,"registry metadata too large");return data
    stage("REGISTRY_TOKEN_FETCH")
    token_response=get("https://auth.docker.io/token?service=registry.docker.io&scope=repository%3Alibrary%2Frust%3Apull",{},65536)
    stage("REGISTRY_TOKEN_PARSE")
    token=json.loads(token_response)["token"]
    hdr={"Authorization":"Bearer "+token,"Accept":"application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json"}
    stage("REGISTRY_MANIFEST_FETCH")
    raw=get(REGISTRY+"/manifests/"+IMAGE_DIGEST,hdr,2*1024**2)
    stage("REGISTRY_MANIFEST_DIGEST")
    require(digest(raw)==IMAGE_DIGEST,"official manifest digest mismatch")
    stage("REGISTRY_MANIFEST_SCHEMA")
    m=json.loads(raw);require(m.get("schemaVersion")==2 and m.get("layers") and "manifests" not in m,"expected exact platform manifest")
    cfg=m["config"]["digest"];require(re.fullmatch(r"sha256:[0-9a-f]{64}",cfg),"invalid config digest")
    stage("REGISTRY_CONFIG_FETCH")
    raw=get(REGISTRY+"/blobs/"+cfg,hdr,2*1024**2,True)
    stage("REGISTRY_CONFIG_DIGEST")
    require(digest(raw)==cfg,"image config digest mismatch")
    stage("REGISTRY_CONFIG_IDENTITY")
    c=json.loads(raw);con=c.get("config",{})
    require(c.get("os")=="linux" and c.get("architecture")=="amd64" and "RUST_VERSION=1.101.0" in con.get("Env",[]) and con.get("Labels",{}).get("org.opencontainers.image.source")=="https://github.com/rust-lang/docker-rust" and not con.get("Volumes"),"official compiler image identity/config refused")
    stage("REGISTRY_VERIFIED")
    print("OFFICIAL MANIFEST/CONFIG VERIFIED",IMAGE_DIGEST,cfg,flush=True)
    return cfg

def bounded_cli(cmd,env,timeout,cap=2*1024**2):
    """Bound both CLI streams before completion. Reap only exact direct CLI.

    Not a descendant/daemon lifecycle claim; container identity cleanup is
    independently required by Controller. Never signal a reaped PGID.
    """
    p=subprocess.Popen(cmd,env=env,stdin=subprocess.DEVNULL,stdout=subprocess.PIPE,stderr=subprocess.PIPE,close_fds=True)
    out=bytearray();err=0;deadline=time.monotonic()+timeout
    try:
        with selectors.DefaultSelector() as sel:
            sel.register(p.stdout,selectors.EVENT_READ,True);sel.register(p.stderr,selectors.EVENT_READ,False)
            while sel.get_map():
                left=deadline-time.monotonic();require(left>0,"Docker metadata deadline")
                ready=sel.select(min(left,.25))
                for key,_ in ready:
                    stream=key.fileobj
                    # Read at most one bounded chunk; count both streams even
                    # if stderr is discarded, never buffer beyond cap.
                    data=os.read(stream.fileno(),min(65536,cap-len(out)-err+1))
                    if not data:sel.unregister(stream);continue
                    require(len(out)+err+len(data)<=cap,"Docker metadata output bound")
                    if key.data:out.extend(data)
                    else:err+=len(data)
        left=deadline-time.monotonic();require(left>0,"Docker metadata deadline")
        require(p.wait(timeout=left)==0,"Docker metadata command failed")
        return bytes(out)
    finally:
        if p.poll() is None:
            p.terminate()
            try:p.wait(timeout=3)
            except subprocess.TimeoutExpired:p.kill();p.wait()
        p.stdout.close();p.stderr.close()

def socket_identity():
    # Only standard rootful local daemon socket, no inherited context/socket.
    canonical=P("/run/docker.sock");alias=P("/var/run/docker.sock")
    st=canonical.lstat()
    require(canonical.resolve(strict=True)==canonical and stat.S_ISSOCK(st.st_mode) and st.st_uid==0 and not st.st_mode&0o002,"unexpected local Docker socket")
    require(alias.resolve(strict=True)==canonical and P("/var/run").resolve(strict=True)==P("/run"),"unexpected Docker socket alias")
    a=alias.lstat();require(stat.S_ISSOCK(a.st_mode) and (a.st_dev,a.st_ino,a.st_uid)==(st.st_dev,st.st_ino,st.st_uid),"Docker socket alias identity mismatch")
    return (st.st_dev,st.st_ino,st.st_uid,st.st_gid,stat.S_IMODE(st.st_mode))

def docker_root_mount(root):
    # Local rootful engine reports its actual data-root. Confirm the exact
    # physical directory and mount filesystem; no guessed / fallback if
    # permission or unusual mount layout prevents verification.
    require(isinstance(root,str) and re.fullmatch(r"/[A-Za-z0-9._/-]+",root),"invalid DockerRootDir")
    path=P(root);require(str(path)==root and ".." not in path.parts and path.resolve(strict=True)==path,"noncanonical DockerRootDir")
    st=path.lstat();require(stat.S_ISDIR(st.st_mode) and st.st_uid==0,"DockerRootDir identity unavailable")
    candidates=[]
    for line in P("/proc/self/mountinfo").read_text().splitlines():
        cols=line.split();m=cols[4]
        if "\\" in m:continue  # safe lexical root cannot descend into an escaped path
        mount=P(m)
        if path.is_relative_to(mount):candidates.append(mount)
    require(candidates,"DockerRootDir filesystem unavailable")
    m=max(candidates,key=lambda x:len(x.parts));require(m.resolve(strict=True)==m and m.is_dir() and st.st_dev==m.stat().st_dev,"DockerRootDir mount mismatch")
    # statvfs may need privilege when the mountpoint is private; fail closed.
    free(m)
    return m

class Controller:
    def __init__(self,run):
        self.run=run;self.uid=os.getuid();self.gid=os.getgid();self.env={"PATH":"/usr/bin:/bin","HOME":str(run/"docker-home"),"DOCKER_CONFIG":str(run/"docker-home"),"LC_ALL":"C"};mkdir(run/"docker-home")
        self.cli=["/usr/bin/docker","--host","unix:///run/docker.sock"]
        self.socket_pin=socket_identity();initial=self.raw_info();self.daemon=initial["ID"]
        self.root_dir=initial["DockerRootDir"];self.root_mount=docker_root_mount(self.root_dir);self.root_dev=self.root_mount.stat().st_dev;self.root_inode=P(self.root_dir).lstat().st_ino
        require(isinstance(self.daemon,str) and self.daemon,"daemon identity absent")
        self.identity=uuid.uuid4().hex;self.sequence=0;self.deadline=time.monotonic()+2100
    def socket_current(self):require(socket_identity()==self.socket_pin,"local Docker socket identity changed")
    def raw_small(self,*args,timeout=15):
        self.socket_current();out=bounded_cli(self.cli+list(args),self.env,timeout);self.socket_current();return out.decode().strip()
    def raw_info(self):
        d=json.loads(self.raw_small("info","--format","{{json .}}"));require(d.get("OSType")=="linux" and d.get("Architecture") in ("x86_64","amd64") and str(d.get("CgroupVersion"))=="2" and "name=seccomp,profile=builtin" in d.get("SecurityOptions",[]) and d.get("MemoryLimit") and d.get("SwapLimit") and d.get("PidsLimit"),"local Docker cgroup/builtin seccomp prerequisite unavailable")
        return d
    def same(self):
        d=self.raw_info();require(d["ID"]==self.daemon and d["DockerRootDir"]==self.root_dir and docker_root_mount(self.root_dir)==self.root_mount and self.root_mount.stat().st_dev==self.root_dev and P(self.root_dir).lstat().st_ino==self.root_inode,"Docker daemon/root filesystem identity changed")
    def small(self,*args,timeout=15):
        self.same();return self.raw_small(*args,timeout=timeout)
    def resources_ok(self):
        self.socket_current();require(self.root_mount.stat().st_dev==self.root_dev and P(self.root_dir).lstat().st_ino==self.root_inode,"DockerRootDir filesystem changed")
        return min(free(self.run),free("/tmp"),free(self.root_mount))>=MIN_FREE and avail_ram()>=MIN_RAM
    def supervised(self,args,label,seconds,cap=LOG_CAP):
        # Supervise CLI only; exact container lifetime handled independently.
        self.same();path=self.run/(label+".log");reason=None
        with path.open("xb") as f:
            p=subprocess.Popen(self.cli+args,env=self.env,stdin=subprocess.DEVNULL,stdout=f,stderr=subprocess.STDOUT,close_fds=True)
            deadline=min(self.deadline,time.monotonic()+seconds)
            try:
                while p.poll() is None:
                    if not self.resources_ok():reason="resource reserve";break
                    if path.stat().st_size>cap:reason="output bound";break
                    if time.monotonic()>=deadline:reason="deadline";break
                    time.sleep(.2)
            finally:
                if p.poll() is None:
                    p.terminate()
                    try:p.wait(timeout=3)
                    except subprocess.TimeoutExpired:p.kill();p.wait()
        self.same();size=path.stat().st_size;log_hash=sha(path) if size<=cap else "not-hashed (output bound)"
        print("PHASE",label,"exit",p.returncode,"stop",reason,"sha256",log_hash,flush=True)
        require(reason is None and p.returncode==0 and size<=cap and self.resources_ok(),"bounded CLI phase failed")
        return path.read_bytes()
    def inspect(self,cid):
        require(re.fullmatch(r"[0-9a-f]{64}",cid),"invalid full container ID")
        rows=json.loads(self.small("container","inspect",cid));require(len(rows)==1 and rows[0]["Id"]==cid,"container mismatch");return rows[0]
    def owned(self,cid,name,label):
        self.same();d=self.inspect(cid);require(d.get("Name")=="/"+name and d["Config"]["Labels"].get("nero.ci.run")==self.identity and d["Config"]["Labels"].get("nero.ci.phase")==label and d["Image"]==self.image_id,"foreign container identity");return d
    def cleanup(self,cid,name,label):
        d=self.owned(cid,name,label)
        if d["State"]["Running"]:
            try:self.small("stop","--time","2",cid,timeout=8)
            except Exception:pass
            d=self.owned(cid,name,label)
            if d["State"]["Running"]:self.small("kill",cid)
        d=self.owned(cid,name,label);require(not d["State"]["Running"] and d["State"]["Status"] in ("exited","created","dead"),"container terminal state unproven")
        self.small("rm",cid,timeout=15)
        # Verify exact daemon and absence by both identity labels and name.
        self.same();ids=self.small("ps","-a","--no-trunc","--filter","label=nero.ci.run="+self.identity,"--format","{{.ID}} {{.Names}}")
        require(not any(r.split()[0]==cid or r.split()[-1]==name for r in ids.splitlines()),"owned container remains")
        # Also independent name and full ID filters, not only mutable label view.
        require(not self.small("ps","-a","--filter","id="+cid,"--format","{{.ID}}") and not self.small("ps","-a","--filter","name=^/"+name+"$","--format","{{.ID}}"),"container absence unproven")
        print("OWNED CONTAINER REMOVED",label,cid,flush=True)
    def container(self,label,mode,binds,env,memory,pids,seconds,cap=LOG_CAP,args=()):
        self.same();self.sequence+=1;name="nero-ci-"+self.identity+"-"+str(self.sequence)
        net="bridge" if mode=="fetch" else "none"
        tmpflags="rw,nosuid,nodev"+("" if mode=="build" else ",noexec")
        cmd=["create","--pull=never","--name",name,"--label","nero.ci.run="+self.identity,"--label","nero.ci.phase="+label,"--user",f"{self.uid}:{self.gid}","--network",net,"--ipc","private","--cgroupns","private","--read-only","--cap-drop","ALL","--security-opt","no-new-privileges=true","--memory",str(memory),"--memory-swap",str(memory),"--cpus","2","--pids-limit",str(pids),"--shm-size","16m","--ulimit","core=0:0","--ulimit","nofile=512:512","--log-driver","none","--restart","no","--workdir","/","--tmpfs",f"/private-home:rw,noexec,nosuid,nodev,size=33554432,uid={self.uid},gid={self.gid},mode=0700","--tmpfs",f"/tmp:{tmpflags},size=134217728,uid={self.uid},gid={self.gid},mode=0700"]
        for path,dst,ro in binds:
            require(path.resolve()==path and (path.is_file() or path.is_dir()) and not path.is_symlink() and path.is_relative_to(self.run),"private mount source refused")
            cmd += ["--mount",f"type=bind,src={path},dst={dst}"+(",readonly,bind-recursive=readonly" if ro else ",bind-recursive=disabled")]
        cmd += ["--entrypoint","/usr/bin/env",IMAGE,"-i"]+[k+"="+v for k,v in env.items()]+["/usr/bin/python3","/harness.py","--inside",mode,str(memory),str(pids),str(self.uid),str(self.gid),json.dumps(self.host_ns),*args]
        cid=None
        try:
            try:
                cid=self.small(*cmd,timeout=30);require(re.fullmatch(r"[0-9a-f]{64}",cid),"unexpected create response")
            except Exception:
                # Late create uncertainty cannot be called cleanup success.
                # No blind delete: reconcile exact named identity if observable.
                try:
                    candidate=self.small("ps","-a","--no-trunc","--filter","name=^/"+name+"$","--format","{{.ID}}")
                    if re.fullmatch(r"[0-9a-f]{64}",candidate):self.cleanup(candidate,name,label)
                except Exception:pass
                raise RuntimeError("create state uncertain; fail; disposable VM teardown")
            d=self.owned(cid,name,label);hc=d["HostConfig"]
            require(d["Config"]["User"]==f"{self.uid}:{self.gid}" and d["Config"]["Entrypoint"]==["/usr/bin/env"] and d["Config"]["Cmd"]==cmd[cmd.index(IMAGE)+1:] and not hc["Privileged"] and hc["ReadonlyRootfs"] and hc["NetworkMode"]==net and hc["PidMode"] in ("", "private") and hc["IpcMode"]=="private" and hc["UTSMode"] in ("", "private") and hc["CgroupnsMode"]=="private" and hc["Memory"]==memory and hc["MemorySwap"]==memory and hc["NanoCpus"]==2_000_000_000 and hc["PidsLimit"]==pids and hc["CapDrop"]==["ALL"] and not hc.get("CapAdd") and not hc.get("Devices") and not hc.get("DeviceRequests") and hc["SecurityOpt"]==["no-new-privileges=true"] and hc["RestartPolicy"]["Name"]=="no","container inspection policy mismatch")
            actual={(x["Source"],x["Destination"],not x["RW"]) for x in d["Mounts"] if x["Type"]=="bind"}
            require(actual=={(str(a),b,c) for a,b,c in binds} and all(m["Type"] in ("bind","tmpfs") for m in d["Mounts"]),"unexpected mounts")
            out=self.supervised(["start","-a",cid],label,seconds,cap)
            done=self.owned(cid,name,label)["State"];require(not done["Running"] and done["Status"]=="exited" and done["ExitCode"]==0 and not done.get("OOMKilled") and not done.get("Error"),"actual container result failed")
            return out
        finally:
            if isinstance(cid,str) and re.fullmatch(r"[0-9a-f]{64}",cid):self.cleanup(cid,name,label)

def inside(mode,memory,pids,uid,gid,host_ns,args):
    expected_env=dict(CARGO_ENV,CARGO_NET_OFFLINE="false",CARGO_REGISTRIES_CRATES_IO_PROTOCOL="sparse",GIT_CONFIG_NOSYSTEM="1",GIT_TERMINAL_PROMPT="0") if mode=="fetch" else CARGO_ENV if mode=="build" else BASE_ENV
    require(dict(os.environ)==expected_env,"unexpected environment")
    require(os.getuid()==uid!=0 and os.getgid()==gid and set(os.getgroups())<= {gid},"nonroot identity mismatch")
    status=dict(x.split(":",1) for x in P("/proc/self/status").read_text().splitlines() if ":" in x)
    require(all(int(status[x].strip(),16)==0 for x in ("CapEff","CapPrm","CapBnd")) and status["NoNewPrivs"].strip()=="1" and status["Seccomp"].strip()=="2" and int(status["Seccomp_filters"].strip())>=1,"privilege fence absent")
    require(all(os.readlink("/proc/self/ns/"+n)!=host_ns[n] for n in ("mnt","pid","net","ipc","uts","cgroup")),"private namespaces absent")
    require(P("/sys/fs/cgroup/memory.max").read_text().strip()==str(memory) and P("/sys/fs/cgroup/memory.swap.max").read_text().strip()=="0" and P("/sys/fs/cgroup/pids.max").read_text().strip()==str(pids),"aggregate cgroup limits absent")
    q,period=map(int,P("/sys/fs/cgroup/cpu.max").read_text().split());require(0<q<=2*period,"CPU cap absent")
    require(not any(P(x).exists() for x in ("/workspace","/home/runner","/host","/var/run/docker.sock")),"unexpected host path")
    for fd in range(3,512):
        try:fcntl.fcntl(fd,fcntl.F_GETFD)
        except OSError as e:require(e.errno==errno.EBADF,"descriptor check failed")
        else:raise RuntimeError("unexpected inherited descriptor")
    mounts={}
    for l in P("/proc/self/mountinfo").read_text().splitlines():
        x,y=l.split(" - ",1);a=x.split();b=y.split();mounts[a[4]]=(set(a[5].split(",")),b[0],set(b[2].split(",")))
    expected_ro=["/","/harness.py"]+(["/src"] if mode in ("fetch","build","preflight") else ["/test-bin"])
    if mode=="build":expected_ro += ["/cargo/registry/"+n for n in ("cache","index","src")]
    require(mounts.get("/",(set(),None,set()))[1]=="overlay" and all("ro" in mounts.get(x,(set(),None,set()))[0] for x in expected_ro),"readonly mount/type fence absent")
    bindfs={"ext4","xfs","overlay","btrfs"}
    require(all(mounts[x][1] in bindfs for x in expected_ro if x!="/"),"unexpected readonly bind filesystem")
    for x,size in (("/tmp",134217728),("/private-home",33554432)):
        p=P(x);st=os.statvfs(x);meta=p.lstat();m=mounts.get(x,(set(),None,set()));flags={"rw","nosuid","nodev"}
        if x=="/private-home" or mode!="build":flags.add("noexec")
        require(m[1]=="tmpfs" and flags<=m[0] and (mode!="build" or x!="/tmp" or "noexec" not in m[0]) and st.f_blocks*st.f_frsize==size and stat.S_ISDIR(meta.st_mode) and meta.st_uid==uid and meta.st_gid==gid and stat.S_IMODE(meta.st_mode)==0o700,"bounded scratch mount/type/identity missing")
    def refuse_write(path,create=False):
        flags=os.O_WRONLY|(os.O_CREAT|os.O_EXCL if create else 0)
        try:fd=os.open(path,flags,0o600)
        except OSError as e:require(e.errno in (errno.EROFS,errno.EACCES,errno.EPERM),"readonly refusal unexpected")
        else:
            os.close(fd)
            if create:P(path).unlink()
            raise RuntimeError("readonly boundary writable")
    refuse_write("/nero-ci-readonly-probe",True)
    if "/src" in expected_ro:refuse_write("/src/Cargo.toml")
    for x in expected_ro[1:]:
        if P(x).is_file():refuse_write(x)
    def own_write(path):
        p=P(path)/"nero-ci-owned-probe";fd=os.open(p,os.O_CREAT|os.O_EXCL|os.O_WRONLY|os.O_NOFOLLOW,0o600)
        try:os.write(fd,b"fixture");require(os.fstat(fd).st_uid==uid,"write probe owner mismatch")
        finally:os.close(fd);p.unlink()
    own_write("/tmp");own_write("/private-home")
    for x in (["/cargo","/target"] if mode=="build" else ["/cargo"] if mode=="fetch" else []):
        m=mounts.get(x,(set(),None,set()));require("rw" in m[0] and m[1] in bindfs and P(x).stat().st_uid==uid,"owned writable bind unavailable");own_write(x)
    if mode!="fetch":
        require([x.split(":")[0].strip() for x in P("/proc/net/dev").read_text().splitlines()[2:]]==["lo"] and len(P("/proc/net/route").read_text().splitlines())==1,"unexpected egress")
        with socket.socket() as s:
            s.settimeout(.2)
            try:s.connect(("192.0.2.1",443))
            except OSError as e:require(e.errno in (errno.ENETUNREACH,errno.EHOSTUNREACH),"network refusal unexpected")
            else:raise RuntimeError("egress available")
        with socket.socket() as s:
            s.bind(("127.0.0.1",0));s.listen(1);s.settimeout(.2)
            with socket.create_connection(s.getsockname(),timeout=.2) as a:
                with s.accept()[0] as b:a.sendall(b"x");require(b.recv(1)==b"x","loopback failure")
    print("CONTAINMENT PASS",mode,flush=True)
    if mode in ("preflight","fetch","build"):
        require(sha(P("/src/Cargo.lock"))==LOCK_SHA and all(sha(P(TOOL)/n)==h for n,h in PINS.items()),"exact lock/toolchain mismatch")
        if mode=="preflight":
            for tool in ("gcc-14","g++-14","make","cmake","pkg-config","readelf","ldd","openssl"):
                require(shutil.which(tool, path=BASE_ENV["PATH"]),"required image compiler/dependency absent; no install")
            require(subprocess.check_output(["gcc-14","-dumpfullversion"],timeout=5).decode().startswith("14."),"GCC14 absent")
            require(subprocess.run(["pkg-config","--exists","openssl"],timeout=5).returncode==0,"OpenSSL headers absent")
            require(subprocess.check_output([TOOL+"/rustc","--version"],timeout=5).decode().startswith("rustc 1.101.0 "),"Rust version mismatch")
            return
        os.chdir("/src")
        if mode=="fetch":
            subprocess.run([TOOL+"/cargo","fetch","--locked","--target","x86_64-unknown-linux-gnu"],check=True,close_fds=True)
            subprocess.run([TOOL+"/cargo","metadata","--locked","--offline","--filter-platform","x86_64-unknown-linux-gnu","--format-version","1"],check=True,stdout=subprocess.DEVNULL,close_fds=True)
            return
        # stdout contains actual Cargo JSON; host selects only exact artifact.
        os.execv(TOOL+"/cargo",[TOOL+"/cargo","test","--locked","--offline","-p","nero-platform-server-core","--lib","--no-run","--message-format=json"])
    require(mode in ("list","test") and len(args)>=1 and sha(P("/test-bin"))==args[0],"test executable mismatch")
    if mode=="list":cmd=["/test-bin","--list","--format","terse"]
    else:
        require(len(args)==2 and args[1] in TESTS,"unexpected test name");cmd=["/test-bin",args[1],"--exact","--test-threads=1"]
    os.execv(cmd[0],cmd)

def host(run,commit):
    stage("HOST_IDENTITY")
    require(sys.platform=="linux" and os.uname().machine=="x86_64" and os.geteuid()!=0 and run.resolve()==run and stat.S_IMODE(run.stat().st_mode)==0o700 and run.stat().st_uid==os.getuid(),"private official x64 runner required")
    stage("HOST_RESOURCES")
    require(free(run)>=HOST_START_FREE and avail_ram()>=10*1024**3,"initial resource budget unavailable")
    git=["/usr/bin/git","-C",str(run/"repo")];env={"PATH":"/usr/bin:/bin","HOME":str(run/"git-home"),"GIT_CONFIG_NOSYSTEM":"1","GIT_TERMINAL_PROMPT":"0"}
    def g(*a):return subprocess.check_output(git+list(a),env=env,stdin=subprocess.DEVNULL,timeout=20).decode().strip()
    stage("SOURCE_GIT_PARENT_TREE")
    require(g("rev-list","--parents","-n","1",commit).split()==[commit,BASE] and g("rev-parse",commit+":platform")==PLATFORM_TREE,"exact parent/tree mismatch")
    stage("SOURCE_GIT_DIFF")
    require(set(g("diff","--name-only",BASE,commit).splitlines())==CHANGED and [p for p in g("ls-tree","-r","--name-only",commit).splitlines() if p.startswith(".github/workflows/")]==[".github/workflows/native-server-acceptance.yml"],"unexpected changed files/workflows")
    stage("SOURCE_ARCHIVE")
    source=run/"archive";mkdir(source)
    proc=subprocess.Popen(git+["archive","--format=tar",commit,"platform"],env=env,stdin=subprocess.DEVNULL,stdout=subprocess.PIPE,stderr=subprocess.DEVNULL,close_fds=True)
    count=size=0
    try:
        with tarfile.open(fileobj=proc.stdout,mode="r|") as tar:
            for m in tar:
                rel=pathlib.PurePosixPath(m.name);count+=1;size+=m.size
                require(count<=6000 and size<=96*1024**2 and rel.parts and rel.parts[0]=="platform" and not rel.is_absolute() and ".." not in rel.parts and (m.isdir() or m.isfile()),"archive entry refused")
                tar.extract(m,path=source,filter="data")
        require(proc.wait(timeout=20)==0,"archive failed")
    finally:
        if proc.poll() is None:proc.kill();proc.wait()
    stage("SOURCE_ARCHIVE_IDENTITY")
    platform=source/"platform";before=manifest(platform)
    require(len(before)==3989 and sha(platform/"Cargo.lock")==LOCK_SHA,"archive/lock mismatch")
    stage("SOURCE_LOCK")
    lock=tomllib.loads((platform/"Cargo.lock").read_text());packages=[p for p in lock["package"] if "source" in p]
    require(len(packages)==553 and all(p["source"]=="registry+https://github.com/rust-lang/crates.io-index" and re.fullmatch(r"[0-9a-f]{64}",p.get("checksum","")) for p in packages),"unofficial/unlocked dependency")
    stage("SOURCE_CARGO_CONFIG")
    configs={str(p.relative_to(platform)):sha(p) for p in platform.rglob("*") if p.name in ("config","config.toml") and p.parent.name==".cargo"}
    require(configs=={".cargo/config.toml":"d2e849330dd26d39352df8aedbaa51717b4933009ae815f48b8a938fe8511fa2","apps/desktop/.cargo/config.toml":"4bd2fe8b51a0d966cac124978b530252928669f69c29925830a9b127a20455c5"},"project cargo config needs independent review")
    config=public_manifest()
    stage("DOCKER_CONTROLLER")
    c=Controller(run);c.host_ns={n:os.readlink("/proc/self/ns/"+n) for n in ("mnt","pid","net","ipc","uts","cgroup")}
    stage("DOCKER_ROOT_CAPACITY")
    require(free(c.root_mount)>=HOST_START_FREE,"Docker root filesystem reserve unavailable")
    stage("DOCKER_IMAGE_PULL")
    c.supervised(["pull","--platform","linux/amd64",IMAGE],"official-image",300)
    stage("DOCKER_IMAGE_INSPECT")
    ii=json.loads(c.small("image","inspect",IMAGE));require(len(ii)==1 and ii[0]["Id"]==config and ii[0]["Os"]=="linux" and ii[0]["Architecture"]=="amd64" and any(x.endswith("@"+IMAGE_DIGEST) for x in ii[0]["RepoDigests"]) and not ii[0]["Config"].get("Volumes"),"pulled image/config mismatch");c.image_id=config
    stage("DOCKER_PRIVATE_SETUP")
    harness=P(__file__).resolve();require(harness.is_relative_to(run),"harness outside owned root")
    for n in ("fetch-cargo","compile-cargo","target","teststage"):mkdir(run/n)
    common=[(harness,"/harness.py",True),(platform,"/src",True)]
    stage("DOCKER_PREFLIGHT")
    c.container("preflight","preflight",common,BASE_ENV,1024**3,64,30)
    fetch_env=dict(CARGO_ENV,CARGO_NET_OFFLINE="false",CARGO_REGISTRIES_CRATES_IO_PROTOCOL="sparse",GIT_CONFIG_NOSYSTEM="1",GIT_TERMINAL_PROMPT="0")
    stage("CARGO_FETCH")
    c.container("fetch","fetch",common+[(run/"fetch-cargo","/cargo",False)],fetch_env,2*1024**3,128,300)
    stage("CARGO_CACHE")
    require(manifest(platform)==before and free(run)>=TARGET_START_FREE and free(c.root_mount)>=MIN_FREE and avail_ram()>=10*1024**3,"source/resource changed after acquisition")
    cache=run/"fetch-cargo"/"registry";cache_before=manifest(cache)
    for n in ("cache","index","src"):
        require((cache/n).is_dir(),"locked registry cache missing")
        (run/"compile-cargo"/"registry"/n).mkdir(parents=True,mode=0o700)
    binds=common+[(run/"compile-cargo","/cargo",False),(run/"target","/target",False)]+[(cache/n,"/cargo/registry/"+n,True) for n in ("cache","index","src")]
    mem=min(12*1024**3,(avail_ram()-MIN_RAM)//4096*4096);require(mem>=9*1024**3,"build memory cap unavailable")
    stage("CARGO_BUILD")
    out=c.container("compile","build",binds,CARGO_ENV,mem,256,1200)
    stage("LINKED_ARTIFACT")
    artifacts=[]
    for line in out.splitlines():
        try:r=json.loads(line)
        except (ValueError,UnicodeDecodeError):continue
        if r.get("reason")=="compiler-artifact" and r.get("target",{}).get("name")=="server" and r.get("target",{}).get("kind")==["lib"] and r.get("profile",{}).get("test") is True and r.get("executable") and r.get("manifest_path")=="/src/crates/server/Cargo.toml" and r.get("target",{}).get("src_path")=="/src/crates/server/src/lib.rs":artifacts.append(P(r["executable"]))
    require(len(artifacts)==1 and artifacts[0].is_relative_to("/target"),"exact linked lib artifact unavailable")
    exe=run/"target"/artifacts[0].relative_to("/target");st=exe.lstat();require(exe.resolve()==exe and stat.S_ISREG(st.st_mode) and st.st_uid==os.getuid() and st.st_nlink==1 and st.st_mode&0o111,"artifact identity refused")
    # Nonexecuting ELF inspection on controller; runtime loader check is
    # still performed only by actual isolated inventory invocation.
    stage("LINKED_ELF")
    elf=subprocess.check_output(["/usr/bin/readelf","-h","-l","-d",str(exe)],env={"PATH":"/usr/bin:/bin","LC_ALL":"C"},timeout=10,stdin=subprocess.DEVNULL)
    require(len(elf)<=1024**2 and b"ELF64" in elf and b"Advanced Micro Devices X86-64" in elf,"unexpected test ELF architecture")
    pin=sha(exe);dst=run/"teststage"/"test-bin";shutil.copyfile(exe,dst);dst.chmod(0o500);require(sha(dst)==pin,"pinned artifact copy mismatch")
    require(manifest(platform)==before and manifest(cache)==cache_before,"source or registry modified")
    print("PINNED SERVER TEST ELF",pin,flush=True)
    testbind=[(harness,"/harness.py",True),(dst,"/test-bin",True)]
    stage("TEST_INVENTORY")
    listed=c.container("inventory","list",testbind,BASE_ENV,2*1024**3,64,20,1024**2,(pin,))
    require(all(listed.decode().splitlines().count(n+": test")==1 for n in TESTS),"actual test inventory mismatch")
    stage("TEST_EXECUTE")
    for i,n in enumerate(TESTS,1):
        require(sha(dst)==pin,"test binary changed")
        out=c.container(f"test-{i:02}","test",testbind,BASE_ENV,2*1024**3,64,90,1024**2,(pin,n))
        require(("test "+n+" ... ok").encode() in out and b"test result: ok. 1 passed; 0 failed; 0 ignored" in out,"exact actual test failed")
        print("EXACT PASS",n,flush=True)
    stage("POST_TEST_PROOF")
    require(sha(dst)==pin and manifest(platform)==before and manifest(cache)==cache_before and not c.small("ps","-a","--filter","label=nero.ci.run="+c.identity,"--format","{{.ID}}"),"post-test proof mismatch")
    stage("COMPLETE")
    print("ELEVEN EXACT UNIT TESTS PASS; no runtime activation",flush=True)

if __name__=="__main__":
    try:
        if sys.argv[1]=="--inside":inside(sys.argv[2],*map(int,sys.argv[3:7]),json.loads(sys.argv[7]),sys.argv[8:])
        else:host(P(sys.argv[1]),sys.argv[2])
    except Exception as exc:
        # No raw exception URL, bearer token, environment, provider or config output.
        print(failure_summary(exc,CURRENT_STAGE),file=sys.stderr,flush=True)
        print("FAIL CLOSED: acceptance incomplete; no retry or activation",file=sys.stderr,flush=True);sys.exit(1)
