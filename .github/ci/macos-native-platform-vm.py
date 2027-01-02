#!/usr/bin/env python3
"""Held native macOS validation in an explicitly approved trusted fresh CI VM.
The VM, not a per-process sandbox, is the build-only boundary. Cargo offline
is not network enforcement. No worker/runtime/provider/deploy/artifacts.
"""
import hashlib,json,os,pathlib,re,shutil,signal,stat,subprocess,sys,tarfile,time,tomllib
P=pathlib.Path
BASE="bd5506babd61a16ce80afc218b1823b9bda79d4e"
SOURCE="8fed89e0126d0557a5ba79ea0658ec981fccd391"
TREE="537c0f2173199cc00a833d8e87eabef79034baa8"
LOCK="691313d350242e4a108e13237a3e57c10804e9e7a85e0141d6a685641d508fb6"
DESKTOP_LOCK="f0f39478fac5cdf26463c5302f749f4244322963d11a8722710c79f3cc636e6f"
RUST="1.101.0"
RUSTUP_VERSION="1.29.3"
RUST_COMMIT="4fe83d837d4fb63f0c49e9bf5c74ea07cb8ced25"
TARGET="aarch64-apple-darwin"
TESTS=('api::bots::held_engine_boundary_tests::actual_create_keeps_defaults_aliases_and_original_installation_checks', 'api::bots::held_engine_boundary_tests::actual_create_native_or_stale_default_is_refused_before_any_install_check', 'api::bots::held_engine_boundary_tests::actual_update_keeps_original_scope_and_never_falls_back_from_native', 'runner::held_engine_dispatch_boundary_tests::real_runner_recognition_retains_every_legacy_engine_and_refuses_native', 'hub::import::held_native_import_tests::actual_hub_import_rejects_native_batch_before_rows_or_events_and_keeps_legacy', 'bot_making::held_native_bot_making_tests::actual_bot_making_choice_refuses_native_before_asks_first_inheritance', 'fallback_chain::tests::held_native_route_refuses_origin_malformed_or_any_explicit_target_without_normalizing', 'fallback_chain::tests::native_reservation_is_a_distinct_next_result_not_an_unavailable_message', 'turn_trouble::tests::recovery_admission_keeps_ordinary_error_cut_and_certificate_guidance_but_native_is_terminal', 'turn_trouble::tests::late_native_reservation_in_fallback_is_terminal_but_generic_keeps_combined_error', 'turn_trouble::tests::actual_thrashing_renewal_transition_runs_only_for_verified_scope')
CHANGED={"platform/crates/server/src/api/bots.rs","platform/crates/server/src/bot_making.rs","platform/crates/server/src/fallback_chain.rs","platform/crates/server/src/hub/import.rs","platform/crates/server/src/leafbot.rs","platform/crates/server/src/runner.rs","platform/crates/server/src/runner_agent.rs","platform/crates/server/src/turn_trouble.rs",".github/ci/macos-native-platform-vm.py",".github/workflows/native-platform-macos-vm-build.yml"}
STAGES=frozenset("ENTRY HOST SOURCE LOCK NATIVE_TOOLS TOOLCHAIN FETCH CACHE SERVER_CHECK TEST_LINK TEST_INVENTORY TEST_EXECUTE POST_PROOF COMPLETE".split())
CURRENT="ENTRY"
DISK_RESERVE=650*1024**2; MEMORY_RESERVE_PERCENT=18; LOG_CAP=16*1024**2

def require(ok,msg):
    if not ok:raise RuntimeError(msg)
def stage(code):
    global CURRENT
    require(code in STAGES,"unknown stage");CURRENT=code;print("MAC_VM_CI_STAGE",code,flush=True)
def error_code(exc):
    # Fixed categories only; never exception text or arbitrary environment.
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

def release_identity(text,cargo):
    rows=text.splitlines();require(rows.count("release: "+RUST)==1 and rows.count("commit-hash: "+RUST_COMMIT)==1 and rows.count("host: "+TARGET)==1 and cargo.startswith("cargo "+RUST+" "),"pinned Rust/Cargo release mismatch")

# The official macos-15-arm64 image recipe installs keg-only Homebrew
# rustup and prepends its opt/bin. Exact documented manager release only;
# no PATH search, brew invocation, installer fallback or arbitrary executable.
def rustup_layout(resolved):
    if resolved==P("/Users/runner/.cargo/bin/rustup"):
        return "RUNNER_HOME_BIN",None
    m=re.fullmatch(r"/opt/homebrew/Cellar/rustup/(1\.29\.3(?:_[1-9][0-9]{0,2})?)/bin/rustup",str(resolved))
    require(m is not None,"unexpected rustup keg/path")
    return "HOMEBREW_KEG_1_29_3",resolved.parent.parent

def manager_identity(path):
    st=path.lstat()
    require(path.resolve(strict=True)==path and stat.S_ISREG(st.st_mode) and st.st_uid in (0,os.getuid()) and st.st_mode&stat.S_IXUSR and not st.st_mode&0o022 and not st.st_mode&(stat.S_ISUID|stat.S_ISGID),"rustup executable identity refused")
    return (st.st_dev,st.st_ino,st.st_uid,stat.S_IMODE(st.st_mode),sha(path))

def rustup_binary(kind,keg,resolved,file_text):
    if "Mach-O 64-bit executable arm64" in file_text and "x86_64" not in file_text:
        return resolved,"DIRECT_ARM64"
    # Official Homebrew env-script layout wraps the same keg's real rustup.
    # Never execute the wrapper or inherit its fallback configuration. The
    # exact libexec path must independently be a native regular executable.
    require(kind=="HOMEBREW_KEG_1_29_3" and keg is not None and "shell script" in file_text.lower(),"unexpected rustup binary format")
    return keg/"libexec"/"bin"/"rustup","HOMEBREW_LIBEXEC_ARM64"

def manager_version(text):
    rows=[line for line in text.splitlines() if line.startswith("rustup ")]
    require(len(rows)==1 and re.fullmatch(r"rustup "+re.escape(RUSTUP_VERSION)+r"(?: \([A-Za-z0-9 ._:+-]{1,128}\))?",rows[0]),"unexpected rustup manager release")

def select_runner_rustup(env):
    # Prefer the official image's fixed Homebrew opt prefix. Retain the
    # original exact conventional runner-home location ONLY if opt absent;
    # invalid existing Homebrew layout is a refusal, not another fallback.
    opt=P("/opt/homebrew/opt/rustup/bin/rustup");home=P("/Users/runner/.cargo/bin/rustup")
    path=opt if os.path.lexists(opt) else home
    print("MAC_VM_RUSTUP_DISCOVERY", "HOMEBREW_OPT" if path==opt else "RUNNER_HOME_BIN_EXPECTED",flush=True)
    require(os.path.lexists(path),"documented rustup path absent")
    resolved=path.resolve(strict=True);kind,keg=rustup_layout(resolved)
    require((path==opt and kind=="HOMEBREW_KEG_1_29_3") or (path==home and kind=="RUNNER_HOME_BIN"),"rustup path category mismatch")
    original_pin=manager_identity(resolved)
    print("MAC_VM_RUSTUP_PATH_CATEGORY",kind,flush=True)
    def file_kind(p):
        raw=subprocess.check_output(["/usr/bin/file","-b",str(p)],env=env,stdin=subprocess.DEVNULL,timeout=10)
        require(len(raw)<=4096,"rustup file metadata bound");return raw.decode()
    actual,layout=rustup_binary(kind,keg,resolved,file_kind(resolved));pin=manager_identity(actual)
    require("Mach-O 64-bit executable arm64" in file_kind(actual) and "x86_64" not in file_kind(actual),"rustup native arm64 file absent")
    require(manager_identity(resolved)==original_pin and manager_identity(actual)==pin and path.resolve(strict=True)==resolved,"rustup path changed")
    print("MAC_VM_RUSTUP_BINARY_LAYOUT",layout,"SHA256",pin[-1],flush=True)
    return actual,pin

def clean_env(run,home="home",tmp="tmp"):
    # This is a deliberately explicit environment, not a process trust fence.
    # No inherited GITHUB_TOKEN/ACTIONS_* runtime/provider key/config, or
    # credential helper. The guest still has GitHub infrastructure/runner state.
    require(home in ("home","test-home") and tmp in ("tmp","test-tmp"),"unexpected scratch choice")
    return {"PATH":"/usr/bin:/bin","HOME":str(run/home),"TMPDIR":str(run/tmp),"GIT_CONFIG_NOSYSTEM":"1","GIT_CONFIG_GLOBAL":"/dev/null","GIT_TERMINAL_PROMPT":"0","LC_ALL":"C"}

class Supervisor:
    def __init__(self,run):self.run=run;self.end=time.monotonic()+3300
    def run_cmd(self,label,cmd,env,cwd,seconds,cap=LOG_CAP):
        require(resource_ok(self.run),"resource reserve unavailable")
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
                # Signal only while direct leader alive, never a stale PGID.
                # Detached children cannot be proved absent by this method.
                if p.poll() is None:
                    try:os.killpg(p.pid,signal.SIGTERM)
                    except ProcessLookupError:pass
                    try:p.wait(timeout=3)
                    except subprocess.TimeoutExpired:
                        if p.poll() is None:p.kill()
                        p.wait()
            p.wait()
        size=log.stat().st_size;h=sha(log) if size<=cap else "output-limit"
        print("MAC_VM_CI_PHASE",label,"exit",p.returncode,"stop",reason,"log_sha256",h,flush=True)
        require(reason is None and p.returncode==0 and size<=cap and resource_ok(self.run),"phase failed; no fallback")
        # Detect remaining same process group after normal leader exit, without
        # signaling it. Not proof of absence of detached descendants; VM teardown
        # is the only trusted lifecycle boundary for any such uncertainty.
        ps=subprocess.run(["/bin/ps","-axo","pgid="],env={"PATH":"/usr/bin:/bin","LC_ALL":"C"},stdin=subprocess.DEVNULL,stdout=subprocess.PIPE,stderr=subprocess.DEVNULL,timeout=5,close_fds=True)
        require(ps.returncode==0 and len(ps.stdout)<=1024**2 and str(p.pid) not in ps.stdout.decode().split(),"same-group process remains; require VM teardown")
        return log.read_bytes()

def run_host(run,commit):
    stage("HOST")
    require(sys.platform=="darwin" and os.uname().machine=="arm64" and os.getuid()!=0 and sys.version_info>=(3,12) and run.resolve()==run and run.is_relative_to("/private/tmp") and stat.S_IMODE(run.stat().st_mode)==0o700 and run.stat().st_uid==os.getuid(),"private macOS arm64 runner required")
    osver=subprocess.check_output(["/usr/bin/sw_vers","-productVersion"],env={"PATH":"/usr/bin:/bin","LC_ALL":"C"},timeout=5,stdin=subprocess.DEVNULL).decode().strip()
    require(re.fullmatch(r"15(?:\.[0-9]+){1,2}",osver),"expected macOS15 runner")
    ram=int(subprocess.check_output(["/usr/sbin/sysctl","-n","hw.memsize"],env={"PATH":"/usr/bin:/bin","LC_ALL":"C"},timeout=5,stdin=subprocess.DEVNULL));cpus=os.cpu_count()
    require(cpus is not None and 1<=cpus<=8 and ram>=6*1024**3,"runner capacity unavailable")
    print("MAC VM HOST",osver,"cpu",cpus,"physical_ram_bytes",ram,flush=True)
    require(resource_ok(run,9*1024**3,35),"initial runner disk/memory budget unavailable")
    for n in ("source","home","tmp","toolchain","cargo","target","test-home","test-tmp","teststage","logs"):mkdir(run/n)
    print("BOUNDARY: trusted disposable public GitHub VM; no per-process isolation or egress enforcement; no worker/runtime",flush=True)
    supervisor=Supervisor(run);env=clean_env(run)
    git=["/usr/bin/git","-C",str(run/"repo")]
    stage("SOURCE")
    def g(*a):return subprocess.check_output(git+list(a),env=env,stdin=subprocess.DEVNULL,timeout=20).decode().strip()
    require(g("rev-list","--parents","-n","1",commit).split()==[commit,BASE] and g("rev-parse",commit+":platform")==TREE,"exact parent/tree mismatch")
    require(set(g("diff","--name-only",BASE,commit).splitlines())==CHANGED and [p for p in g("ls-tree","-r","--name-only",commit).splitlines() if p.startswith(".github/workflows/")]==[".github/workflows/native-platform-macos-vm-build.yml"],"unexpected changed files/workflows")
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
    stage("NATIVE_TOOLS")
    # Trust only official hosted runner's installed Xcode and native tools.
    developer=P(subprocess.check_output(["/usr/bin/xcode-select","-p"],env=env,timeout=10).decode().strip()).resolve(strict=True)
    require(re.fullmatch(r"/Applications/Xcode[^/]*\.app/Contents/Developer",str(developer)),"official Xcode developer path absent")
    sdk=P(subprocess.check_output(["/usr/bin/xcrun","--sdk","macosx","--show-sdk-path"],env=env,timeout=10).decode().strip()).resolve(strict=True);require(sdk.is_relative_to(developer),"SDK outside selected Xcode")
    toolpaths=[]
    # Apple SQLCipher links CommonCrypto; CMake is needed by aws-lc where
    # selected. pkg-config checked if installed; do not require gratuitous
    # optional tool or install anything on failure. Actual Cargo build decides.
    for name,needed in (("cmake",True),("pkg-config",False)):
        q=next((P(p)/name for p in ("/opt/homebrew/bin","/usr/local/bin","/usr/bin") if (P(p)/name).is_file()),None)
        if q is None:require(not needed,"runner native build tool absent");continue
        q=q.resolve(strict=True);require(q.is_relative_to("/opt/homebrew/Cellar") or q.is_relative_to("/usr/local/Cellar") or q.is_relative_to("/usr/bin"),"native tool path refused")
        toolpaths.append(str(q.parent));supervisor.run_cmd("native-"+name,[q,"--version"],env,run,10,65536)
    stage("TOOLCHAIN")
    rustup,manager_pin=select_runner_rustup(env)
    fetch_env=dict(env,RUSTUP_HOME=str(run/"toolchain"),CARGO_HOME=str(run/"cargo"),RUSTUP_DIST_SERVER="https://static.rust-lang.org",RUSTUP_UPDATE_ROOT="https://static.rust-lang.org/rustup",CARGO_REGISTRIES_CRATES_IO_PROTOCOL="sparse",CARGO_TERM_COLOR="never",CARGO_NET_RETRY="0")
    require(manager_identity(rustup)==manager_pin,"rustup identity changed before version")
    manager=supervisor.run_cmd("rustup-manager-version",[rustup,"--version"],fetch_env,run,10,65536).decode()
    manager_version(manager);require(manager_identity(rustup)==manager_pin,"rustup identity changed before installation")
    print("MAC_VM_RUSTUP_MANAGER_VERIFIED",RUSTUP_VERSION,flush=True)
    # Only official pinned Rust distribution via runner-provided rustup. Its
    # official release checksums verified by rustup; actual version/commit/host
    # checked below. No arbitrary install scripts or fallback version.
    supervisor.run_cmd("rustup",[rustup,"toolchain","install",RUST+"-"+TARGET,"--profile","minimal","--no-self-update"],fetch_env,run,300)
    require(manager_identity(rustup)==manager_pin,"rustup identity changed during installation")
    binpath=run/"toolchain"/"toolchains"/(RUST+"-"+TARGET)/"bin";rustc=binpath/"rustc";cargo=binpath/"cargo";rustdoc=binpath/"rustdoc"
    v=supervisor.run_cmd("rust-version",[rustc,"-vV"],env,run,10,65536).decode();cv=supervisor.run_cmd("cargo-version",[cargo,"--version"],env,run,10,65536).decode();release_identity(v,cv)
    pins={x.name:sha(x) for x in (rustc,cargo,rustdoc)};print("MAC TOOLCHAIN SHA256",json.dumps(pins,sort_keys=True),flush=True)
    stage("FETCH")
    fenv=dict(fetch_env,PATH=str(binpath)+":/usr/bin:/bin",RUSTC=str(rustc),RUSTDOC=str(rustdoc))
    # Networked phase: trusted Cargo only, exact crates.io lock, no Git deps,
    # no build scripts/test/provider/install credentials. Network allowlist is
    # a command/source policy, NOT OS egress enforcement.
    supervisor.run_cmd("locked-public-fetch",[cargo,"fetch","--locked","--target",TARGET],fenv,src,420)
    stage("CACHE");supervisor.run_cmd("offline-metadata",[cargo,"metadata","--locked","--offline","--filter-platform",TARGET,"--format-version","1"],dict(fenv,CARGO_NET_OFFLINE="true"),src,180)
    cache=run/"cargo"/"registry"/"cache";archives=list(cache.glob("*/*.crate"));require(archives,"no registry archives")
    require(all(p.is_file() and not p.is_symlink() and p.name in packages and sha(p)==packages[p.name] for p in archives),"locked crate archive hash mismatch")
    registry_before=file_manifest(run/"cargo"/"registry"/"src");require(registry_before,"unpacked registry source cache absent")
    require(file_manifest(src)==before and resource_ok(run,6*1024**3,35),"post-fetch resource/source proof unavailable")
    cenv=dict(env,PATH=str(binpath)+":"+":".join(toolpaths)+":/usr/bin:/bin",SDKROOT=str(sdk),DEVELOPER_DIR=str(developer),CARGO_HOME=str(run/"cargo"),CARGO_TARGET_DIR=str(run/"target"),RUSTC=str(rustc),RUSTDOC=str(rustdoc),CARGO_NET_OFFLINE="true",CARGO_BUILD_JOBS="1",CARGO_INCREMENTAL="0",CARGO_PROFILE_DEV_DEBUG="0",CARGO_PROFILE_TEST_DEBUG="0",RUST_MIN_STACK="8388608",RUST_TEST_THREADS="1",CARGO_TERM_COLOR="never")
    # The owner explicitly chose the trusted disposable VM for this stage.
    # Cargo offline stops Cargo fetching, not arbitrary process egress. The
    # reviewed exact public source and locked build dependencies are trusted.
    stage("SERVER_CHECK");supervisor.run_cmd("server-check",[cargo,"check","--locked","--offline","-p","nero-platform-server-core","--lib"],cenv,src,1000)
    print("MAC SERVER LIB TYPECHECK PASS; not linked/tests",flush=True)
    require(file_manifest(src)==before and file_manifest(run/"cargo"/"registry"/"src")==registry_before and all(sha(binpath/n)==h for n,h in pins.items()) and resource_ok(run,4*1024**3,28),"test-link capacity/source unavailable after check")
    stage("TEST_LINK");out=supervisor.run_cmd("held-test-link",[cargo,"test","--locked","--offline","-p","nero-platform-server-core","--lib","--no-run","--message-format=json"],cenv,src,1500)
    arts=[]
    for line in out.splitlines():
        try:r=json.loads(line)
        except (ValueError,UnicodeDecodeError):continue
        if r.get("reason")=="compiler-artifact" and r.get("target",{}).get("name")=="server" and r.get("target",{}).get("kind")==["lib"] and r.get("profile",{}).get("test") is True and r.get("manifest_path")==str(src/"crates/server/Cargo.toml") and r.get("target",{}).get("src_path")==str(src/"crates/server/src/lib.rs") and r.get("executable"):arts.append(P(r["executable"]))
    require(len(arts)==1,"exact linked server test artifact absent");exe=arts[0];s=exe.lstat();require(exe.resolve()==exe and exe.is_relative_to(run/"target") and stat.S_ISREG(s.st_mode) and s.st_uid==os.getuid() and s.st_nlink==1 and s.st_mode&0o111,"test executable refused")
    arch=subprocess.check_output(["/usr/bin/file","-b",str(exe)],env=env,timeout=10,stdin=subprocess.DEVNULL).decode();require("Mach-O 64-bit executable arm64" in arch,"native ARM64 Mach-O identity mismatch")
    pin=sha(exe);dst=run/"teststage"/"server-test";shutil.copyfile(exe,dst);dst.chmod(0o500);require(sha(dst)==pin,"test executable copy mismatch")
    print("PINNED ARM64 TEST MACH-O",pin,flush=True)
    # Only eleven source-reviewed benign unit tests, not general server suite
    # or App::open/serve. Fresh private test HOME/TMP, exact explicit env.
    tenv=dict(clean_env(run,"test-home","test-tmp"),RUST_MIN_STACK="8388608",RUST_TEST_THREADS="1")
    stage("TEST_INVENTORY");listed=supervisor.run_cmd("inventory",[dst,"--list","--format","terse"],tenv,run/"teststage",20,1024**2)
    require(all(listed.decode().splitlines().count(n+": test")==1 for n in TESTS),"exact test inventory missing")
    stage("TEST_EXECUTE")
    for i,n in enumerate(TESTS,1):
        require(sha(dst)==pin,"test executable changed")
        out=supervisor.run_cmd(f"held-test-{i:02}",[dst,n,"--exact","--test-threads=1"],tenv,run/"teststage",90,1024**2)
        require(("test "+n+" ... ok").encode() in out and b"test result: ok. 1 passed; 0 failed; 0 ignored" in out,"exact test result failed")
        print("MAC EXACT PASS",n,flush=True)
    stage("POST_PROOF");require(sha(dst)==pin and file_manifest(src)==before and all(sha(binpath/n)==h for n,h in pins.items()) and all(sha(p)==packages[p.name] for p in archives) and file_manifest(run/"cargo"/"registry"/"src")==registry_before,"post-test source/toolchain/cache changed")
    stage("COMPLETE");print("MAC ELEVEN HELD TESTS PASS; trusted disposable VM only; no runtime/desktop/artifact",flush=True)

if __name__=="__main__":
    try:run_host(P(sys.argv[1]),sys.argv[2])
    except Exception as e:
        print("MAC_VM_CI_FAIL_CLOSED",CURRENT,error_code(e),file=sys.stderr,flush=True);sys.exit(1)
