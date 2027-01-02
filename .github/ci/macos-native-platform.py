#!/usr/bin/env python3
"""HELD source-only draft: one owner-approved disposable public macOS CI job.
No live server, worker, model, provider, installer, signing, artifact or deploy.
"""
import ast,errno,hashlib,json,os,pathlib,re,resource,shutil,signal,stat,subprocess,sys,tarfile,time,tomllib
P=pathlib.Path
BASE="bd5506babd61a16ce80afc218b1823b9bda79d4e"
SOURCE="8fed89e0126d0557a5ba79ea0658ec981fccd391"
TREE="537c0f2173199cc00a833d8e87eabef79034baa8"
LOCK="691313d350242e4a108e13237a3e57c10804e9e7a85e0141d6a685641d508fb6"
DESKTOP_LOCK="f0f39478fac5cdf26463c5302f749f4244322963d11a8722710c79f3cc636e6f"
RUST="1.101.0"
RUST_COMMIT="4fe83d837d4fb63f0c49e9bf5c74ea07cb8ced25"
TARGET="aarch64-apple-darwin"
TESTS=('api::bots::held_engine_boundary_tests::actual_create_keeps_defaults_aliases_and_original_installation_checks', 'api::bots::held_engine_boundary_tests::actual_create_native_or_stale_default_is_refused_before_any_install_check', 'api::bots::held_engine_boundary_tests::actual_update_keeps_original_scope_and_never_falls_back_from_native', 'runner::held_engine_dispatch_boundary_tests::real_runner_recognition_retains_every_legacy_engine_and_refuses_native', 'hub::import::held_native_import_tests::actual_hub_import_rejects_native_batch_before_rows_or_events_and_keeps_legacy', 'bot_making::held_native_bot_making_tests::actual_bot_making_choice_refuses_native_before_asks_first_inheritance', 'fallback_chain::tests::held_native_route_refuses_origin_malformed_or_any_explicit_target_without_normalizing', 'fallback_chain::tests::native_reservation_is_a_distinct_next_result_not_an_unavailable_message', 'turn_trouble::tests::recovery_admission_keeps_ordinary_error_cut_and_certificate_guidance_but_native_is_terminal', 'turn_trouble::tests::late_native_reservation_in_fallback_is_terminal_but_generic_keeps_combined_error', 'turn_trouble::tests::actual_thrashing_renewal_transition_runs_only_for_verified_scope')
CHANGED={"platform/crates/server/src/api/bots.rs","platform/crates/server/src/bot_making.rs","platform/crates/server/src/fallback_chain.rs","platform/crates/server/src/hub/import.rs","platform/crates/server/src/leafbot.rs","platform/crates/server/src/runner.rs","platform/crates/server/src/runner_agent.rs","platform/crates/server/src/turn_trouble.rs",".github/ci/macos-native-platform.py",".github/workflows/native-platform-macos-build.yml"}
STAGES=frozenset("ENTRY HOST SOURCE LOCK SANDBOX TOOLCHAIN FETCH CACHE SERVER_CHECK TEST_LINK TEST_INVENTORY TEST_EXECUTE POST_PROOF COMPLETE".split())
CURRENT="ENTRY"
DISK_RESERVE=650*1024**2; MEMORY_RESERVE_PERCENT=18; LOG_CAP=16*1024**2

def require(ok,msg):
    if not ok:raise RuntimeError(msg)
def stage(code):
    global CURRENT
    require(code in STAGES,"unknown stage");CURRENT=code;print("MAC_CI_STAGE",code,flush=True)
def error_code(exc):
    return {RuntimeError:"GUARD_OR_RUNTIME",PermissionError:"PERMISSION",FileNotFoundError:"NOT_FOUND",TimeoutError:"TIMEOUT",subprocess.TimeoutExpired:"SUBPROCESS_TIMEOUT",subprocess.CalledProcessError:"SUBPROCESS_EXIT",ValueError:"VALUE_ERROR",json.JSONDecodeError:"JSON_DECODE",OSError:"OS_ERROR",tarfile.TarError:"ARCHIVE_ERROR"}.get(type(exc),"OTHER")
def sha(p):
    with p.open("rb") as f:return hashlib.file_digest(f,"sha256").hexdigest()
def mkdir(p):p.mkdir(mode=0o700);require(p.resolve()==p and stat.S_IMODE(p.stat().st_mode)==0o700 and p.stat().st_uid==os.getuid(),"directory identity refused")
def memory_percent(text):
    m=re.search(r"^System-wide memory free percentage: ([0-9]{1,3})%$",text,re.M)
    require(m is not None and 0<=int(m[1])<=100,"memory pressure unavailable");return int(m[1])
def pressure():
    r=subprocess.run(["/usr/bin/memory_pressure","-Q"],env={"PATH":"/usr/bin:/bin","LC_ALL":"C"},stdin=subprocess.DEVNULL,stdout=subprocess.PIPE,stderr=subprocess.DEVNULL,timeout=5,close_fds=True)
    require(r.returncode==0 and len(r.stdout)<4096,"memory pressure probe failed");return memory_percent(r.stdout.decode())
def resource_ok(run,minimum=DISK_RESERVE,percent=MEMORY_RESERVE_PERCENT):
    return min(shutil.disk_usage(run).free,shutil.disk_usage("/private/tmp").free)>=minimum and pressure()>=percent

def file_manifest(root):
    out={}
    for p in sorted(root.rglob("*")):
        require(not p.is_symlink() and (p.is_dir() or p.is_file()),"unexpected source/cache object")
        if p.is_file():out[str(p.relative_to(root))]=(p.stat().st_size,sha(p),stat.S_IMODE(p.stat().st_mode))
    return out

def lock_packages(text):
    data=tomllib.loads(text);pkgs=[p for p in data["package"] if "source" in p]
    require(len(pkgs)==553 and all(p["source"]=="registry+https://github.com/rust-lang/crates.io-index" and re.fullmatch(r"[0-9a-f]{64}",p.get("checksum","")) for p in pkgs),"unofficial or unlocked dependency")
    by_name={p["name"]+"-"+p["version"]+".crate":p["checksum"] for p in pkgs};require(len(by_name)==len(pkgs),"duplicate registry archive identity");return by_name

def atom(path):
    s=str(path);require(s.startswith("/") and re.fullmatch(r"/[A-Za-z0-9._/+-]*",s) and ".." not in P(s).parts,"unsafe sandbox path");return '"'+s+'"'
def scheme(run,developer,tools,mode):
    # Deny default. No personal/runner HOME, keychains, Docker socket or
    # ambient project path. Distinct compile and test scopes.
    require(mode in ("probe","build","test"),"invalid sandbox mode")
    xcode=developer.parent.parent
    scratch=("test-home","test-tmp") if mode=="test" else ("home","tmp")
    read=["/System","/usr/lib","/usr/bin","/bin",str(xcode),str(run/"probe"),str(run/"teststage")]+[str(run/n) for n in scratch]
    write=[str(run/n) for n in scratch]
    if mode=="probe":write.append(str(run/"probe"))
    exe=["/usr/bin","/bin",str(xcode),str(run/"teststage")]
    if mode!="test":
        read += [str(run/n) for n in ("source","toolchain","cargo","target")]+[str(p) for p in tools]
        write += [str(run/n) for n in ("cargo","target")]
        exe += [str(run/n) for n in ("toolchain","target")]+[str(p) for p in tools]
    metadata=["/","/private","/private/tmp","/Applications","/usr","/usr/lib","/usr/bin","/bin","/System",str(run)]
    rules=["(version 1)","(deny default)","(allow process-fork)","(allow sysctl-read)","(allow process-exec "+" ".join("(subpath "+atom(p)+")" for p in exe)+")","(allow file-read-metadata "+" ".join("(literal "+atom(p)+")" for p in metadata)+")","(allow file-read* "+" ".join("(subpath "+atom(p)+")" for p in read)+" (literal \"/dev/null\") (literal \"/dev/urandom\") (literal \"/dev/random\"))","(allow file-write* "+" ".join("(subpath "+atom(p)+")" for p in write)+" (literal \"/dev/null\"))","(deny network*)"]
    if mode=="build":rules.append("(deny file-write* (subpath "+atom(run/"cargo"/"registry")+"))")
    return "\n".join(rules)+"\n"

class Supervisor:
    def __init__(self,run):self.run=run;self.end=time.monotonic()+3300;self.policies={}
    def pin_policy(self,path):
        st=path.lstat();require(path.resolve()==path and path.is_relative_to(self.run/"policy") and stat.S_ISREG(st.st_mode) and st.st_uid==os.getuid() and stat.S_IMODE(st.st_mode)==0o600,"sandbox policy identity refused")
        self.policies[str(path)]=(st.st_dev,st.st_ino,sha(path))
    def policy_current(self,cmd):
        if str(cmd[0])!="/usr/bin/sandbox-exec":return
        require(len(cmd)>=4 and cmd[1]=="-f" and str(cmd[2]) in self.policies,"unreviewed sandbox policy")
        path=P(cmd[2]);st=path.lstat();require(path.resolve()==path and stat.S_ISREG(st.st_mode) and st.st_uid==os.getuid() and stat.S_IMODE(st.st_mode)==0o600 and (st.st_dev,st.st_ino,sha(path))==self.policies[str(path)],"sandbox policy changed")
    def run_cmd(self,label,cmd,env,cwd,seconds,cap=LOG_CAP):
        self.policy_current(cmd);require(resource_ok(self.run),"resource reserve unavailable")
        log=self.run/"logs"/(label+".log");reason=None
        with log.open("xb") as f:
            p=subprocess.Popen(["/usr/bin/nice","-n","15",*map(str,cmd)],env=env,cwd=cwd,stdin=subprocess.DEVNULL,stdout=f,stderr=subprocess.STDOUT,close_fds=True,start_new_session=True)
            deadline=min(self.end,time.monotonic()+seconds)
            try:
                while p.poll() is None:
                    if time.monotonic()>=deadline:reason="deadline";break
                    if log.stat().st_size>cap:reason="output limit";break
                    if not resource_ok(self.run):reason="resource reserve";break
                    time.sleep(1)
            finally:
                # Only signal while direct leader is alive; no stale PGID kill.
                # Cannot prove detached descendant cleanup on macOS; any
                # abnormal result holds source and relies on disposable VM teardown.
                if p.poll() is None:
                    try:os.killpg(p.pid,signal.SIGTERM)
                    except ProcessLookupError:pass
                    try:p.wait(timeout=3)
                    except subprocess.TimeoutExpired:
                        if p.poll() is None:p.kill()
                        p.wait()
            p.wait()
        self.policy_current(cmd);size=log.stat().st_size;h=sha(log) if size<=cap else "output-limit"
        print("MAC_CI_PHASE",label,"exit",p.returncode,"stop",reason,"log_sha256",h,flush=True)
        require(reason is None and p.returncode==0 and size<=cap and resource_ok(self.run),"phase failed; no fallback")
        return log.read_bytes()

def run_host(run,commit):
    stage("HOST")
    require(sys.platform=="darwin" and os.uname().machine=="arm64" and os.getuid()!=0 and sys.version_info>=(3,12) and run.resolve()==run and run.is_relative_to("/private/tmp") and stat.S_IMODE(run.stat().st_mode)==0o700 and run.stat().st_uid==os.getuid(),"standard private macOS arm64 runner required")
    require(resource_ok(run,9*1024**3,35),"initial runner disk/memory budget unavailable")
    for n in ("source","home","tmp","toolchain","cargo","target","probe","policy","test-home","test-tmp","teststage","logs"):mkdir(run/n)
    supervisor=Supervisor(run)
    git=["/usr/bin/git","-C",str(run/"repo")];env={"PATH":"/usr/bin:/bin","HOME":str(run/"home"),"TMPDIR":str(run/"tmp"),"GIT_CONFIG_NOSYSTEM":"1","GIT_TERMINAL_PROMPT":"0","LC_ALL":"C"}
    stage("SOURCE")
    def g(*a):return subprocess.check_output(git+list(a),env=env,stdin=subprocess.DEVNULL,timeout=20).decode().strip()
    require(g("rev-list","--parents","-n","1",commit).split()==[commit,BASE] and g("rev-parse",commit+":platform")==TREE,"exact parent/tree mismatch")
    require(set(g("diff","--name-only",BASE,commit).splitlines())==CHANGED and [p for p in g("ls-tree","-r","--name-only",commit).splitlines() if p.startswith(".github/workflows/")]==[".github/workflows/native-platform-macos-build.yml"],"unexpected changed files/workflows")
    a=subprocess.Popen(git+["archive","--format=tar",commit,"platform"],env=env,stdin=subprocess.DEVNULL,stdout=subprocess.PIPE,stderr=subprocess.DEVNULL,close_fds=True)
    count=size=0
    try:
        with tarfile.open(fileobj=a.stdout,mode="r|") as tar:
            for m in tar:
                rel=pathlib.PurePosixPath(m.name);count+=1;size+=m.size
                require(count<=6000 and size<=96*1024**2 and rel.parts and rel.parts[0]=="platform" and not rel.is_absolute() and ".." not in rel.parts and (m.isdir() or m.isfile()),"archive entry refused")
                tar.extract(m,path=run/"source",filter="data")
        require(a.wait(timeout=20)==0,"archive failed")
    finally:
        if a.poll() is None:a.kill();a.wait()
    src=run/"source"/"platform";before=file_manifest(src)
    require(len(before)==3989 and sha(src/"Cargo.lock")==LOCK and sha(src/"apps/desktop/Cargo.lock")==DESKTOP_LOCK,"source/lock mismatch")
    stage("LOCK");packages=lock_packages((src/"Cargo.lock").read_text());configs={str(p.relative_to(src)):sha(p) for p in src.rglob("*") if p.name in ("config","config.toml") and p.parent.name==".cargo"}
    require(configs=={".cargo/config.toml":"d2e849330dd26d39352df8aedbaa51717b4933009ae815f48b8a938fe8511fa2","apps/desktop/.cargo/config.toml":"4bd2fe8b51a0d966cac124978b530252928669f69c29925830a9b127a20455c5"},"unexpected Cargo config")
    # Only trusted official runner tools. Select exact installed Xcode SDK and
    # physical CMake/pkg-config binaries; no apt/brew/network install fallback.
    developer=P(subprocess.check_output(["/usr/bin/xcode-select","-p"],env=env,timeout=10).decode().strip()).resolve(strict=True)
    require(re.fullmatch(r"/Applications/Xcode[^/]*\.app/Contents/Developer",str(developer)),"official Xcode developer path absent")
    sdk=P(subprocess.check_output(["/usr/bin/xcrun","--sdk","macosx","--show-sdk-path"],env=env,timeout=10).decode().strip()).resolve(strict=True);require(sdk.is_relative_to(developer),"SDK outside selected Xcode")
    toolroots=[];toolpaths=[]
    for name in ("cmake","pkg-config"):
        q=next((P(p)/name for p in ("/opt/homebrew/bin","/usr/local/bin","/usr/bin") if (P(p)/name).is_file()),None);require(q is not None,"runner native build tool absent")
        q=q.resolve(strict=True);require(q.is_relative_to("/opt/homebrew/Cellar") or q.is_relative_to("/usr/local/Cellar") or q.is_relative_to("/usr/bin"),"tool path refused")
        # Cellar package root only; no broad Homebrew access.
        toolroots.append(q.parent if q.is_relative_to("/usr/bin") else q.parent.parent);toolpaths.append(str(q.parent))
    stage("SANDBOX");sb=run/"policy"/"offline.sb";sb.write_text(scheme(run,developer,toolroots,"probe"));sb.chmod(0o600);supervisor.pin_policy(sb)
    # Fresh synthetic canary outside owned mount, not a user/runner profile.
    import tempfile
    outside=P(tempfile.mkdtemp(prefix="nero-ci-outside-",dir="/private/tmp"));(outside/"canary").write_bytes(b"fixture")
    probe=run/"probe"/"probe.py";probe.write_text('''import os,sys,socket,errno\nowned,outside=sys.argv[1:]\nwith open(owned+'/positive','xb') as f:f.write(b'fixture')\nassert open(owned+'/positive','rb').read()==b'fixture'\nfor path,mode in ((outside+'/canary','rb'),(outside+'/forbidden','xb')):\n try:open(path,mode)\n except OSError as e:assert e.errno in (errno.EPERM,errno.EACCES)\n else:raise RuntimeError('outside access')\nwith socket.socket() as s:\n s.settimeout(.2)\n try:s.connect(('192.0.2.1',443))\n except OSError as e:assert e.errno in (errno.EPERM,errno.EACCES)\n else:raise RuntimeError('egress available')\nprint('SYNTHETIC OFFLINE FENCE PASS')\n''')
    sandbox=["/usr/bin/sandbox-exec","-f",str(sb)];python=developer/"usr/bin/python3"
    require(python.is_file(),"Xcode Python probe unavailable")
    result=supervisor.run_cmd("sandbox-probe",sandbox+[str(python),str(probe),str(run/"probe"),str(outside)],env,run,20,65536)
    require(b"SYNTHETIC OFFLINE FENCE PASS" in result and not (outside/"forbidden").exists(),"synthetic isolation proof absent")
    # Only own synthetic canary, exact directory created above; no cleanup of
    # runner home or unrelated state. Job VM teardown handles any uncertain descendants.
    (outside/"canary").unlink();outside.rmdir()
    stage("TOOLCHAIN")
    rustup=P("/Users/runner/.cargo/bin/rustup");require(rustup.is_file() and rustup.resolve(strict=True).is_relative_to("/Users/runner/.cargo/bin"),"official runner rustup absent")
    fetch_env=dict(env,RUSTUP_HOME=str(run/"toolchain"),CARGO_HOME=str(run/"cargo"),RUSTUP_DIST_SERVER="https://static.rust-lang.org",RUSTUP_UPDATE_ROOT="https://static.rust-lang.org/rustup",CARGO_REGISTRIES_CRATES_IO_PROTOCOL="sparse",CARGO_TERM_COLOR="never")
    # Public official toolchain acquisition only; Rustup verifies official
    # distribution checksums. Exact compiler release commit+host checked below.
    supervisor.run_cmd("rustup",[rustup,"toolchain","install",RUST+"-"+TARGET,"--profile","minimal","--no-self-update"],fetch_env,run,300)
    binpath=run/"toolchain"/"toolchains"/(RUST+"-"+TARGET)/"bin";rustc=binpath/"rustc";cargo=binpath/"cargo";rustdoc=binpath/"rustdoc"
    version=supervisor.run_cmd("rust-version",sandbox+[rustc,"-vV"],env,run,10,65536).decode()
    require("release: "+RUST in version and "commit-hash: "+RUST_COMMIT in version and "host: "+TARGET in version,"pinned compiler identity mismatch")
    cv=supervisor.run_cmd("cargo-version",sandbox+[cargo,"--version"],env,run,10,65536);require(cv.startswith(("cargo "+RUST+" ").encode()),"Cargo release mismatch")
    pins={x.name:sha(x) for x in (rustc,cargo,rustdoc)};print("MAC TOOLCHAIN SHA256",json.dumps(pins,sort_keys=True),flush=True)
    stage("FETCH")
    fenv=dict(fetch_env,PATH=str(binpath)+":/usr/bin:/bin",RUSTC=str(rustc),RUSTDOC=str(rustdoc))
    # Networked trusted Cargo fetch only; no build scripts, test, provider,
    # Git credential, project executable, arbitrary installer or live service.
    supervisor.run_cmd("locked-public-fetch",[cargo,"fetch","--locked","--target",TARGET],fenv,src,420)
    stage("CACHE")
    # Trusted offline metadata populates crate source cache before sealing.
    supervisor.run_cmd("offline-metadata",sandbox+[cargo,"metadata","--locked","--offline","--filter-platform",TARGET,"--format-version","1"],dict(fenv,CARGO_NET_OFFLINE="true"),src,180)
    cache=run/"cargo"/"registry"/"cache";archives=list(cache.glob("*/*.crate"));require(archives,"no registry archives")
    require(all(p.is_file() and not p.is_symlink() and p.name in packages and sha(p)==packages[p.name] for p in archives),"locked crate archive hash mismatch")
    registry_before=file_manifest(run/"cargo"/"registry")
    require(file_manifest(src)==before and resource_ok(run,6*1024**3,35),"post-fetch resource/source proof unavailable")
    build_sb=run/"policy"/"build.sb";build_sb.write_text(scheme(run,developer,toolroots,"build"));build_sb.chmod(0o600);supervisor.pin_policy(build_sb);sandbox=["/usr/bin/sandbox-exec","-f",str(build_sb)]
    # Real sealed cache + source refusal, exact harmless files only.
    sealed=run/"probe"/"sealed.py";sealed.write_text('import os,sys,errno\nfor p in sys.argv[1:]:\n try:fd=os.open(p,os.O_WRONLY)\n except OSError as e:assert e.errno in (errno.EPERM,errno.EACCES,errno.EROFS)\n else:os.close(fd);raise RuntimeError("readonly input writable")\nprint("SEALED INPUTS PASS")\n')
    proof=supervisor.run_cmd("sealed-inputs",sandbox+[str(python),str(sealed),str(src/"Cargo.toml"),str(archives[0])],env,run,20,65536);require(b"SEALED INPUTS PASS" in proof,"sealed input proof absent")
    cenv=dict(env,PATH=str(binpath)+":"+":".join(toolpaths)+":/usr/bin:/bin",SDKROOT=str(sdk),DEVELOPER_DIR=str(developer),CARGO_HOME=str(run/"cargo"),CARGO_TARGET_DIR=str(run/"target"),RUSTC=str(rustc),RUSTDOC=str(rustdoc),CARGO_NET_OFFLINE="true",CARGO_BUILD_JOBS="1",CARGO_INCREMENTAL="0",CARGO_PROFILE_DEV_DEBUG="0",CARGO_PROFILE_TEST_DEBUG="0",RUST_MIN_STACK="8388608",RUST_TEST_THREADS="1",CARGO_TERM_COLOR="never")
    for tool in ("cmake","pkg-config"):
        executable=next((P(p)/tool for p in toolpaths if (P(p)/tool).is_file()),None);require(executable is not None,"pinned tool missing")
        supervisor.run_cmd("native-tool-"+tool,sandbox+[executable,"--version"],cenv,run,10,65536)
    stage("SERVER_CHECK");supervisor.run_cmd("server-check",sandbox+[cargo,"check","--locked","--offline","-p","nero-platform-server-core","--lib"],cenv,src,1000)
    print("MAC SERVER LIB TYPECHECK PASS; not linked/tests",flush=True)
    require(file_manifest(src)==before and file_manifest(run/"cargo"/"registry")==registry_before and all(sha(binpath/n)==h for n,h in pins.items()) and resource_ok(run,4*1024**3,28),"test-link capacity/source unavailable after check")
    stage("TEST_LINK");out=supervisor.run_cmd("held-test-link",sandbox+[cargo,"test","--locked","--offline","-p","nero-platform-server-core","--lib","--no-run","--message-format=json"],cenv,src,1500)
    arts=[]
    for line in out.splitlines():
        try:r=json.loads(line)
        except (ValueError,UnicodeDecodeError):continue
        if r.get("reason")=="compiler-artifact" and r.get("target",{}).get("name")=="server" and r.get("target",{}).get("kind")==["lib"] and r.get("profile",{}).get("test") is True and r.get("manifest_path")==str(src/"crates/server/Cargo.toml") and r.get("target",{}).get("src_path")==str(src/"crates/server/src/lib.rs") and r.get("executable"):arts.append(P(r["executable"]))
    require(len(arts)==1,"exact linked server test artifact absent");exe=arts[0];s=exe.lstat();require(exe.resolve()==exe and exe.is_relative_to(run/"target") and stat.S_ISREG(s.st_mode) and s.st_uid==os.getuid() and s.st_nlink==1 and s.st_mode&0o111,"test executable refused")
    arch=subprocess.check_output(["/usr/bin/file","-b",str(exe)],env=env,timeout=10,stdin=subprocess.DEVNULL).decode();require("Mach-O 64-bit executable arm64" in arch,"native ARM64 Mach-O identity mismatch")
    pin=sha(exe);dst=run/"teststage"/"server-test";shutil.copyfile(exe,dst);dst.chmod(0o500);require(sha(dst)==pin,"test executable copy mismatch")
    print("PINNED ARM64 TEST MACH-O",pin,flush=True)
    # Fresh test environment, no source registry/cargo/provider credentials or
    # runtime dispatch. Same exact sandbox is fail-closed; tests do not open App.
    test_sb=run/"policy"/"test.sb";test_sb.write_text(scheme(run,developer,toolroots,"test"));test_sb.chmod(0o600);supervisor.pin_policy(test_sb);sandbox=["/usr/bin/sandbox-exec","-f",str(test_sb)]
    # Verify the separate test fence denies source/cache reads and executable
    # writes; no model/tool host access. Network denial re-probed by same fixture.
    testprobe=run/"probe"/"test-sealed.py";testprobe.write_text('import os,sys,socket,errno\nfor p in sys.argv[1:3]:\n try:fd=os.open(p,os.O_RDONLY)\n except OSError as e:assert e.errno in (errno.EPERM,errno.EACCES)\n else:os.close(fd);raise RuntimeError("build input accessible")\ntry:fd=os.open(sys.argv[3],os.O_WRONLY)\nexcept OSError as e:assert e.errno in (errno.EPERM,errno.EACCES,errno.EROFS)\nelse:os.close(fd);raise RuntimeError("test executable writable")\nwith socket.socket() as s:\n s.settimeout(.2)\n try:s.connect(("192.0.2.1",443))\n except OSError as e:assert e.errno in (errno.EPERM,errno.EACCES)\n else:raise RuntimeError("egress available")\nprint("TEST FENCE PASS")\n')
    tenv=dict(env,HOME=str(run/"test-home"),TMPDIR=str(run/"test-tmp"),RUST_MIN_STACK="8388608",RUST_TEST_THREADS="1")
    proof=supervisor.run_cmd("test-fence",sandbox+[str(python),str(testprobe),str(src/"Cargo.toml"),str(archives[0]),str(dst)],tenv,run,20,65536);require(b"TEST FENCE PASS" in proof,"test fence proof absent")
    stage("TEST_INVENTORY");listed=supervisor.run_cmd("inventory",sandbox+[dst,"--list","--format","terse"],tenv,run/"teststage",20,1024**2)
    require(all(listed.decode().splitlines().count(n+": test")==1 for n in TESTS),"exact test inventory missing")
    stage("TEST_EXECUTE")
    for i,n in enumerate(TESTS,1):
        require(sha(dst)==pin,"test executable changed")
        out=supervisor.run_cmd(f"held-test-{i:02}",sandbox+[dst,n,"--exact","--test-threads=1"],tenv,run/"teststage",90,1024**2)
        require(("test "+n+" ... ok").encode() in out and b"test result: ok. 1 passed; 0 failed; 0 ignored" in out,"exact test result failed")
        print("MAC EXACT PASS",n,flush=True)
    stage("POST_PROOF");require(sha(dst)==pin and file_manifest(src)==before and all(sha(binpath/n)==h for n,h in pins.items()) and all(sha(p)==packages[p.name] for p in archives) and file_manifest(run/"cargo"/"registry")==registry_before,"post-test source/toolchain/cache changed")
    stage("COMPLETE");print("MAC ELEVEN HELD TESTS PASS; no runtime activation, desktop not built, no artifact",flush=True)

if __name__=="__main__":
    try:run_host(P(sys.argv[1]),sys.argv[2])
    except Exception as e:
        print("MAC_CI_FAIL_CLOSED",CURRENT,error_code(e),file=sys.stderr,flush=True);sys.exit(1)
