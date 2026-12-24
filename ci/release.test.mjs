import assert from 'node:assert/strict';
import { execFileSync, spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { after, before, describe, test } from 'node:test';
import { fileURLToPath } from 'node:url';

const source = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const version = /^version = "(.*)"/m.exec(fs.readFileSync(path.join(source, 'rust/Cargo.toml'), 'utf8'))[1];
const tag = `v${version}`;
const next = '99.0.0-alpha.1';
const token = 'test-token-5e1f';
const word = ['zebra', 'corn'].join('');
const certificate = Buffer.from('fake certificate');
const sha256 = (data) => createHash('sha256').update(data).digest('hex');
const installerName = (v = version) => `TuxThing_${v}_x64-setup.exe`;
const certificateName = 'TuxThing-code-signing.cer';
const replaced = ['gh', 'curl', 'cargo', 'npm', 'node', 'openssl', 'osslsigncode', 'dbus-daemon', 'grep', 'ssh', 'copr-cli', 'cargo-deny'];

// ---- fake tools ----

const fakes = {
  ssh: `echo "ssh $*" >>"$FAKE/log"
repos="$FAKE/remotes/\${1#*@}"
[[ -d "$repos" ]] || { echo "ssh: no route to host" >&2; exit 255; }
cd "$repos"
eval "exec git \${2#git-}"`,
  gh: `echo "gh $*" >>"$FAKE/log"
[[ ! -e "$FAKE/gh-down" || "$1" == auth ]] || { echo "error connecting to api.github.com" >&2; exit 1; }
case "$1 $2" in
  "auth status") ;;
  "release view")
    [[ -e "$FAKE/github-release" ]] || { echo "release not found" >&2; exit 1; }
    cat "$FAKE/github-release" ;;
  "release create")
    [[ ! -e "$FAKE/gh-create-fails" ]] || { echo "HTTP 502" >&2; exit 1; }
    shift 3
    while (($#)); do
      case "$1" in
        --notes-file) [[ -f "$2" ]] || { echo "no notes file $2" >&2; exit 1; }; cp "$2" "$FAKE/published-notes"; shift ;;
        --repo|--title) shift ;;
        --*) ;;
        *) [[ -f "$1" ]] || { echo "no file $1" >&2; exit 1; }; mkdir -p "$FAKE/assets"; cp "$1" "$FAKE/assets/" ;;
      esac
      shift
    done
    echo false >"$FAKE/github-release" ;;
  *) echo "unexpected gh $*" >&2; exit 1 ;;
esac`,
  curl: `echo "curl $*" >>"$FAKE/log"
out=""; header=""; url=""
while (($#)); do
  case "$1" in
    -o) out=$2; shift ;;
    -H) header=$(cat "\${2#@}"); shift ;;
    --proto|--max-time) shift ;;
    -*) ;;
    *) url=$1 ;;
  esac
  shift
done
[[ "$header" == "PRIVATE-TOKEN: ${token}" ]] || { echo "curl: (22) 401" >&2; exit 22; }
case "$url" in
  https://gitlab.example.test/api/v4/projects/example%2Ftuxthing/pipelines\\?*) from="$FAKE/pipelines.json" ;;
  https://gitlab.example.test/api/v4/projects/example%2Ftuxthing/packages/generic/tuxthing/*) from="$FAKE/registry/\${url##*/}" ;;
  *) echo "unexpected url $url" >&2; exit 1 ;;
esac
[[ -f "$from" ]] || { echo "curl: (7) could not connect" >&2; exit 7; }
cp "$from" "$out"`,
  cargo: `echo "cargo $*" >>"$FAKE/log"
[[ -z "\${GITLAB_TOKEN:-}\${ORIGIN_TOKEN:-}" ]] || { echo "cargo can see the token" >&2; exit 1; }
case "$1" in
  vendor) mkdir -p vendor/crate; echo "by ${word}" >vendor/crate/AUTHORS ;;
  build)
    profile=debug
    [[ " $* " != *" --release "* ]] || profile=release
    mkdir -p "$CARGO_TARGET_DIR/$profile"
    cp "$FAKE/binary" "$CARGO_TARGET_DIR/$profile/tuxthing" ;;
esac`,
  npm: `echo "npm $*" >>"$FAKE/log"
[[ "$1" != audit || ! -e "$FAKE/npm-advisory" ]] || exit 1
if [[ "$*" == "run package -- bundle"* ]]; then
  [[ " $* " == *" --no-sign "* ]] && text=unsigned || text="signed by sha256:$(sha256sum <"$TUXTHING_SIGN_PFX" | cut -d' ' -f1)"
  nsis=src-tauri/target/x86_64-pc-windows-msvc/release/bundle/nsis
  mkdir -p "$nsis"
  echo "$text" >"$nsis/${installerName()}"
fi
[[ "$1" != version ]] || sed -i "s/^  \\"version\\": \\".*\\"/  \\"version\\": \\"$2\\"/" package.json package-lock.json`,
  node: `if [[ "$1" == --test || "$1" == *.js ]]; then
  echo "node $*" >>"$FAKE/log"
  [[ ! -e "$FAKE/web-fails" || "$*" != *web/test* ]] || exit 1
  [[ ! -e "$FAKE/es2018-fails" || "$*" != *check-es2018* ]] || exit 1
  exit 0
fi
exec "$REAL_NODE" "$@"`,
  openssl: `while (($#)); do case "$1" in -in) in=$2 ;; -out) out=$2 ;; esac; shift; done
cp "$in" "$out"`,
  osslsigncode: `echo "osslsigncode $*" >>"$FAKE/log"
while (($#)); do case "$1" in -CAfile) ca=$2 ;; -require-leaf-hash) leaf=$2 ;; -in) in=$2 ;; esac; shift; done
[[ "$leaf" == "sha256:$(sha256sum <"$ca" | cut -d' ' -f1)" ]] || exit 1
"$REAL_GREP" -q "signed by $leaf" "$in"`,
  'cargo-deny': `[[ "$*" != --version ]] || { echo "cargo-deny 0.22.3"; exit 0; }
echo "cargo-deny $*" >>"$FAKE/log"
[[ ! -e "$FAKE/advisory" || "$*" != *"$(cat "$FAKE/advisory")"* ]]`,
  'copr-cli': `echo "copr-cli $*" >>"$FAKE/log"
[[ ! -e "$FAKE/copr-fails" || "$*" != *build-package* ]]`,
  'dbus-daemon': 'exit 0',
  grep: `if [[ -e "$FAKE/grep-fails" && " $* " == *" -rn "* ]]; then exit 2; fi
exec "$REAL_GREP" "$@"`,
};

// ---- fixture ----

let root;
let base;
let count = 0;

const which = (name) => process.env.PATH.split(':').map((dir) => path.join(dir, name)).find((file) => fs.existsSync(file));

function environment(dir, extra = {}) {
  return {
    PATH: path.join(root, 'bin'),
    HOME: path.join(dir, 'home'),
    TMPDIR: path.join(dir, 'tmp'),
    LANG: 'C',
    FAKE: dir,
    REAL_NODE: process.execPath,
    REAL_GREP: which('grep'),
    CARGO_TARGET_DIR: path.join(dir, 'target'),
    GIT_CONFIG_NOSYSTEM: '1',
    GIT_CONFIG_GLOBAL: path.join(dir, 'gitconfig'),
    GIT_SSH: path.join(root, 'bin/ssh'),
    GIT_SSH_VARIANT: 'simple',
    GIT_TERMINAL_PROMPT: '0',
    ...extra,
  };
}

function git(dir, cwd, ...args) {
  return execFileSync('git', args, { cwd: path.join(dir, cwd), env: environment(dir), encoding: 'utf8', stdio: 'pipe' }).trim();
}

const pipeline = (id, status, sha, ref = tag) => ({ id, status, sha, ref });

class Sandbox {
  constructor() {
    this.dir = path.join(root, `case-${++count}`);
    fs.cpSync(base, this.dir, { recursive: true, verbatimSymlinks: true });
    this.out = path.join(this.dir, 'out');
  }

  file(name) { return path.join(this.dir, name); }
  write(name, data = '') {
    fs.mkdirSync(path.dirname(this.file(name)), { recursive: true });
    fs.writeFileSync(this.file(name), data);
  }
  remove(name) { fs.rmSync(this.file(name), { recursive: true }); }
  git(...args) { return git(this.dir, 'work', ...args); }
  log() { return fs.existsSync(this.file('log')) ? fs.readFileSync(this.file('log'), 'utf8') : ''; }
  denylist(data) { this.write('work/.release-denylist', data); }
  pipelines(...list) { this.write('pipelines.json', JSON.stringify(list)); }

  remote(host, ref) {
    const cwd = `remotes/${host}/example/${host === 'github.com' ? 'TuxThing' : 'tuxthing'}.git`;
    try { return git(this.dir, cwd, 'rev-parse', '-q', '--verify', ref); } catch { return ''; }
  }
  origin(ref) { return this.remote('gitlab.example.test', ref); }
  github(ref) { return this.remote('github.com', ref); }

  commit(message = 'Change') {
    this.git('add', '-A');
    this.git('commit', '-qm', message);
    this.git('tag', '-f', '-a', tag, '-m', tag);
    this.pushed();
  }
  pushed() {
    this.git('push', '-qf', 'origin', 'main', `refs/tags/${tag}`);
    this.pipelines(pipeline(1, 'success', this.git('rev-parse', 'HEAD')));
    fs.rmSync(this.file('log'), { force: true });
  }

  installer(text = `signed by sha256:${sha256(certificate)}`, cert = certificate) {
    this.write(`out/${installerName()}`, Buffer.concat([Buffer.from([0, 1, 2]), Buffer.from(text)]));
    if (cert) this.write(`out/${certificateName}`, cert);
  }

  archPackage(name, text = 'clean') {
    this.write('package/usr/bin/program', text);
    fs.mkdirSync(this.file('work/packages/arch'), { recursive: true });
    execFileSync('tar', ['--zstd', '-cf', this.file(`work/packages/arch/${name}`), '-C', this.file('package'), 'usr']);
  }

  async exec(command, args, { env = {}, input = '' } = {}) {
    const child = spawn(command, args, { cwd: this.file('work'), env: environment(this.dir, { GITLAB_TOKEN: token, ...env }) });
    let output = '';
    child.stdout.on('data', (data) => { output += data; });
    child.stderr.on('data', (data) => { output += data; });
    child.stdin.on('error', () => {});
    child.stdin.end(input);
    const code = await new Promise((resolve) => { child.on('close', resolve); });
    assert.ok(!output.includes(token), 'the token was printed');
    assert.ok(!this.log().includes(token), 'the token was on a command line');
    return { code, output };
  }
  release(args, options) { return this.exec('scripts/release.sh', [...args, '--out', this.out], options); }
  publish(...args) { return this.release(['--publish', '--yes', ...args]); }

  async refuses(pattern, run = this.publish()) {
    const main = this.github('refs/heads/main');
    const result = await run;
    assert.notEqual(result.code, 0, result.output);
    assert.match(result.output, pattern);
    assert.equal(this.github('refs/heads/main'), main, 'github main moved');
    assert.doesNotMatch(this.log(), /gh release create/);
    return result;
  }

  async publishes(run = this.publish()) {
    const result = await run;
    assert.equal(result.code, 0, result.output);
    this.assertPublished();
    return result;
  }
  assertPublished() {
    assert.equal(this.github('refs/heads/main^{tree}'), this.git('rev-parse', `${tag}^{tree}`));
    assert.equal(this.github('refs/heads/main~1'), git(base, 'work', 'rev-parse', 'public'));
    assert.equal(this.github(`refs/tags/${tag}^{commit}`), this.github('refs/heads/main'));
    assert.ok(fs.existsSync(this.file(`assets/tuxthing-${version}.tar.gz`)));
  }
}

before(() => {
  root = fs.mkdtempSync(path.join(os.tmpdir(), 'release-test-'));
  base = path.join(root, 'base');
  const bin = path.join(root, 'bin');
  fs.mkdirSync(bin);
  for (const dir of ['/usr/local/bin', '/usr/bin', '/bin']) {
    if (!fs.existsSync(dir)) continue;
    for (const name of fs.readdirSync(dir)) {
      const link = path.join(bin, name);
      if (!replaced.includes(name) && !fs.existsSync(link)) {
        fs.rmSync(link, { force: true });
        fs.symlinkSync(path.join(dir, name), link);
      }
    }
  }
  for (const [name, body] of Object.entries(fakes)) {
    fs.writeFileSync(path.join(bin, name), `#!/bin/bash\nset -euo pipefail\n${body}\n`, { mode: 0o755 });
  }

  for (const dir of ['work', 'home', 'tmp', 'remotes']) fs.mkdirSync(path.join(base, dir), { recursive: true });
  const work = path.join(base, 'work');
  const files = execFileSync('git', ['ls-files', '-z'], { cwd: source, encoding: 'utf8' }).split('\0').filter(Boolean);
  for (const file of files) {
    fs.mkdirSync(path.dirname(path.join(work, file)), { recursive: true });
    fs.copyFileSync(path.join(source, file), path.join(work, file));
  }
  const readme = path.join(work, 'packaging/rust/README.md');
  const documented = fs.readFileSync(readme, 'utf8').replace(/^(- SHA-256 of `TuxThing-code-signing\.cer`: `)[0-9A-F]{64}`$/m, `$1${sha256(certificate).toUpperCase()}\``);
  assert.ok(documented.includes(sha256(certificate).toUpperCase()), 'packaging/rust/README.md no longer documents the certificate in the expected form');
  fs.writeFileSync(readme, documented);
  fs.writeFileSync(path.join(work, 'packaging/rust/smoke.sh'), '#!/bin/bash\n[[ -f "$1" ]]\n', { mode: 0o755 });
  fs.writeFileSync(path.join(work, '.release-denylist'), `# personal\n${word}\n\nquokka[0-9]+\n`);
  fs.writeFileSync(path.join(base, 'binary'), Buffer.from([0x7f, 0x45, 0x4c, 0x46, 0, 0, 1, 2]));

  const setup = (cwd, ...args) => git(base, cwd, ...args);
  setup('work', 'init', '-q', '-b', 'main');
  setup('work', 'config', 'user.name', 'Private Person');
  setup('work', 'config', 'user.email', 'private@example.test');
  setup('work', 'config', 'tuxthing.publicName', 'Public Name');
  setup('work', 'config', 'tuxthing.publicEmail', 'public@example.test');
  setup('work', 'remote', 'add', 'origin', 'git@gitlab.example.test:example/tuxthing.git');
  setup('work', 'remote', 'add', 'github', 'git@github.com:example/TuxThing.git');
  for (const repo of ['gitlab.example.test/example/tuxthing.git', 'github.com/example/TuxThing.git']) {
    fs.mkdirSync(path.join(base, 'remotes', repo), { recursive: true });
    setup(`remotes/${repo}`, 'init', '-q', '--bare', '-b', 'main');
  }
  setup('work', '-c', 'user.name=Public Name', '-c', 'user.email=public@example.test', 'commit', '-q', '--allow-empty', '-m', 'TuxThing v0.0.1');
  setup('work', 'tag', '-a', 'v0.0.1', '-m', 'v0.0.1');
  setup('work', 'branch', 'public');
  setup('work', 'push', '-q', 'github', 'public:main');
  setup('work', 'add', '-A');
  setup('work', 'commit', '-qm', `Release ${tag}`);
  setup('work', 'tag', '-a', tag, '-m', tag);
  setup('work', 'push', '-q', 'origin', 'main', 'refs/tags/v0.0.1', `refs/tags/${tag}`);
  setup('work', 'fetch', '-q', 'origin');
  setup('work', 'branch', '-q', '--set-upstream-to=origin/main', 'main');
  fs.writeFileSync(path.join(base, 'pipelines.json'), JSON.stringify([pipeline(1, 'success', setup('work', 'rev-parse', 'HEAD'))]));
  fs.rmSync(path.join(base, 'log'), { force: true });
});

after(() => fs.rmSync(root, { recursive: true, force: true }));

// ---- publish ----

describe('publish', { concurrency: 3 }, () => {
  test('puts one public commit, the tag and the release on github', async () => {
    const box = new Sandbox();
    const { output } = await box.publishes();
    assert.equal(git(box.dir, 'work', 'log', '-1', '--format=%an %ae %cn %ce', 'public'), 'Public Name public@example.test Public Name public@example.test');
    assert.match(box.log(), /gh release create .*--verify-tag/);
    assert.match(output, /git push --atomic github/);
    assert.match(output, /not scanned: tuxthing-\S+-vendor\.tar\.xz/);
    assert.doesNotMatch(fs.readFileSync(box.file('out/SHA256SUMS'), 'utf8'), /release-notes/);
  });

  test('a dry run pushes nothing and calls neither GitLab nor gh', async () => {
    const box = new Sandbox();
    const main = box.github('refs/heads/main');
    const { code, output } = await box.release(['--publish', '--dry-run'], { env: { GITLAB_TOKEN: '' } });
    assert.equal(code, 0, output);
    assert.match(output, /would require a passed GitLab pipeline/);
    assert.equal(box.github('refs/heads/main'), main);
    assert.doesNotMatch(box.log(), /^(gh|curl) |receive-pack/m);
    assert.ok(!fs.existsSync(box.out));
  });

  test('answering no keeps everything local and a rerun publishes', async () => {
    const box = new Sandbox();
    const main = box.github('refs/heads/main');
    const { code, output } = await box.release(['--publish'], { input: 'n\n' });
    assert.equal(code, 0, output);
    assert.match(output, /not published/);
    assert.equal(box.github('refs/heads/main'), main);
    await box.publishes();
  });

  test('--from-ci publishes the files the pipeline built', async () => {
    const box = new Sandbox();
    const built = await box.release(['--artefacts']);
    assert.equal(built.code, 0, built.output);
    fs.renameSync(box.out, box.file('registry'));
    await box.publishes(box.publish('--from-ci'));
  });

  test('--from-ci refuses a file that does not match its checksum', async () => {
    const box = new Sandbox();
    await box.release(['--artefacts']);
    fs.renameSync(box.out, box.file('registry'));
    fs.appendFileSync(box.file(`registry/tuxthing-${version}-vendor.tar.xz`), 'x');
    await box.refuses(/do not match their SHA256SUMS/, box.publish('--from-ci'));
  });

  test('--from-ci refuses when a download fails', async () => {
    const box = new Sandbox();
    await box.refuses(/could not download SHA256SUMS/, box.publish('--from-ci'));
  });

  test('refuses when github main moved', async () => {
    const box = new Sandbox();
    box.git('push', '-qf', 'github', 'main:main');
    await box.refuses(/github main is at .*never force/);
  });

  test('refuses a tag on github that this clone did not make', async () => {
    const box = new Sandbox();
    box.git('push', '-q', 'github', `refs/tags/${tag}`);
    await box.refuses(/github already has .*publish from the clone that pushed it/);
  });

  test('refuses when github cannot be read', async () => {
    const box = new Sandbox();
    box.remove('remotes/github.com');
    await box.refuses(/cannot read github/);
  });
});

// ---- publish from the pipeline ----

describe('the github-release job', { concurrency: 3 }, () => {
  const pacman = version.replaceAll('-', '');
  const packages = [`tuxthing-${pacman}-1-x86_64.pkg.tar.zst`, `tuxthing-desktop-${pacman}-1-x86_64.pkg.tar.zst`];

  async function built(prepare = () => {}) {
    const box = new Sandbox();
    prepare(box);
    const artefacts = await box.release(['--artefacts']);
    assert.equal(artefacts.code, 0, artefacts.output);
    fs.renameSync(box.out, box.file('work/dist'));
    box.installer();
    fs.renameSync(box.out, box.file('work/windows'));
    for (const name of packages) box.archPackage(name);
    box.write('list', `${word}\n`);
    box.git('branch', '-qD', 'public');
    box.git('remote', 'remove', 'github');
    box.git('config', '--unset', 'tuxthing.publicName');
    box.git('config', '--unset', 'tuxthing.publicEmail');
    box.git('checkout', '-q', '--detach', tag);
    box.remove('log');
    return box;
  }
  const publish = (box, env = {}) => box.exec('ci/github-release.sh', [], { env: {
    GITLAB_TOKEN: '', CI_COMMIT_TAG: tag, GITHUB_RELEASE_TOKEN: token, RELEASE_DENYLIST: box.file('list'),
    TUXTHING_GITHUB_URL: 'git@github.com:example/TuxThing.git', ...env,
  } });
  const editOnGithub = (box, file, text) => {
    box.git('worktree', 'add', '-q', '--detach', box.file('web'), box.github('refs/heads/main'));
    fs.mkdirSync(path.dirname(box.file(`web/${file}`)), { recursive: true });
    fs.writeFileSync(box.file(`web/${file}`), text);
    git(box.dir, 'web', 'add', '-A');
    git(box.dir, 'web', 'commit', '-qm', 'Edit on github');
    git(box.dir, 'web', 'push', '-q', 'git@github.com:example/TuxThing.git', 'HEAD:refs/heads/main');
    box.git('worktree', 'remove', '--force', box.file('web'));
  };

  test('publishes every file as the identity of the last release', async () => {
    const box = await built();
    await box.publishes(publish(box));
    assert.deepEqual(fs.readdirSync(box.file('assets')).sort(), [
      'SHA256SUMS', certificateName, installerName(), ...packages, `tuxthing-${version}.tar.gz`,
      `tuxthing-${version}-vendor.tar.xz`, `tuxthing-${version}-${os.machine()}-linux.tar.gz`,
    ].sort());
    const sums = fs.readFileSync(box.file('assets/SHA256SUMS'), 'utf8');
    for (const name of [...packages, installerName()]) assert.ok(sums.includes(name));
    assert.equal(git(box.dir, 'work', 'log', '-1', '--format=%an %ae', 'public'), 'Public Name public@example.test');
    assert.doesNotMatch(box.log(), /^(cargo|curl) /m);
  });

  test('publishes when main has moved on since the tag', async () => {
    const box = await built();
    const later = box.git('commit-tree', `${tag}^{tree}`, '-p', `${tag}^{commit}`, '-m', 'Later');
    box.git('push', '-q', 'origin', `${later}:refs/heads/main`);
    await box.publishes(publish(box));
  });

  test('refuses a tag that is not on main', async () => {
    const box = await built();
    box.git('push', '-qf', 'origin', `${tag}^{commit}~1:refs/heads/main`);
    await box.refuses(/is not on origin\/main/, publish(box));
  });

  test('refuses to undo an edit made on github', async () => {
    const box = await built();
    editOnGithub(box, 'docs/from-github.txt', 'hello\n');
    const { output } = await box.refuses(/lacks the edits above/, publish(box));
    assert.match(output, /from-github\.txt/);
  });

  test('publishes over an edit made on github that the tag has', async () => {
    const box = await built((sandbox) => {
      sandbox.write('work/docs/from-github.txt', 'hello\n');
      sandbox.commit();
    });
    editOnGithub(box, 'docs/from-github.txt', 'hello\n');
    const { code, output } = await publish(box);
    assert.equal(code, 0, output);
    assert.equal(box.github('refs/heads/main^{tree}'), box.git('rev-parse', `${tag}^{tree}`));
  });

  test('publishes over an edit made on github that main took and then rewrote', async () => {
    const box = await built((sandbox) => {
      sandbox.write('work/docs/from-github.txt', 'hello\n');
      sandbox.commit('Take the edit');
      sandbox.write('work/docs/from-github.txt', 'reworded\n');
      sandbox.commit('Reword it');
    });
    editOnGithub(box, 'docs/from-github.txt', 'hello\n');
    const { code, output } = await publish(box);
    assert.equal(code, 0, output);
    assert.equal(box.github('refs/heads/main^{tree}'), box.git('rev-parse', `${tag}^{tree}`));
  });

  test('refuses when github main holds no release of ours', async () => {
    const box = await built();
    const stranger = box.git('commit-tree', `${tag}^{tree}`, '-m', 'Something else');
    box.git('push', '-qf', 'git@github.com:example/TuxThing.git', `${stranger}:refs/heads/main`);
    await box.refuses(/no commit that is one of our releases/, publish(box));
  });

  test('a fresh clone finishes a publish that failed after the push', async () => {
    const box = await built();
    box.write('gh-create-fails');
    assert.notEqual((await publish(box)).code, 0);
    box.remove('gh-create-fails');
    box.git('checkout', '-q', '--detach', tag);
    box.git('branch', '-qD', 'public');
    box.git('tag', '-d', `public/${tag}`);
    const { output } = await box.publishes(publish(box));
    assert.match(output, /already there from an earlier run/);
  });

  const refusals = {
    'without a denylist': [{ RELEASE_DENYLIST: '' }, () => {}, /nothing goes public unscanned/],
    'without a GitHub token': [{ GITHUB_RELEASE_TOKEN: '' }, () => {}, /GITHUB_RELEASE_TOKEN/],
    'for another tag': [{}, (box) => box.write('work/dist/SHA256SUMS', `${'0'.repeat(64)}  tuxthing-${version}.tar.gz\n`), /do not match their SHA256SUMS/],
    'with an unsigned installer': [{}, (box) => box.write(`work/windows/${installerName()}`, 'unsigned'), /does not verify against/],
    'without the installer': [{}, (box) => { box.remove('work/windows'); box.write('work/windows/other', ''); }, /missing TuxThing_/],
    'without the desktop package': [{}, (box) => box.remove(`work/packages/arch/${packages[1]}`), /expected the two packages/],
    'with personal data in a package': [{}, (box) => box.archPackage(packages[1], word), /personal data found in tuxthing-desktop/],
  };
  for (const [name, [env, prepare, message]] of Object.entries(refusals)) {
    test(`refuses ${name}`, async () => {
      const box = await built();
      prepare(box);
      await box.refuses(message, publish(box, env));
    });
  }

  test('copr points both packages at the tag, the service first, and stops on a failed build', async () => {
    const box = new Sandbox();
    const env = { CI_COMMIT_TAG: tag, COPR_CONFIG: box.file('copr') };
    assert.equal((await box.exec('ci/copr.sh', [], { env })).code, 0);
    const calls = box.log().trim().split('\n');
    assert.deepEqual(calls.map((line) => /(edit-package-scm|build-package) .*--name (\S+)/.exec(line).slice(1).join(' ')),
      ['edit-package-scm tuxthing', 'build-package tuxthing', 'edit-package-scm tuxthing-desktop', 'build-package tuxthing-desktop']);
    assert.match(calls[0], new RegExp(`--commit ${tag} `));
    box.remove('log');
    box.write('copr-fails');
    assert.notEqual((await box.exec('ci/copr.sh', [], { env })).code, 0);
    assert.doesNotMatch(box.log(), /tuxthing-desktop/);
  });
});

// ---- partial failures ----

describe('after a partial failure', { concurrency: 3 }, () => {
  test('a rejected tag leaves github main alone and a rerun publishes', async () => {
    const box = new Sandbox();
    const hook = 'remotes/github.com/example/TuxThing.git/hooks/update';
    box.write(hook, '#!/bin/sh\ncase "$1" in refs/tags/*) exit 1 ;; esac\n');
    fs.chmodSync(box.file(hook), 0o755);
    await box.refuses(/github did not take the push/);
    assert.equal(box.github(`refs/tags/${tag}`), '');
    box.remove(hook);
    await box.publishes();
  });

  test('the printed gh command works after gh release create failed', async () => {
    const box = new Sandbox();
    box.write('gh-create-fails');
    const { code, output } = await box.publish();
    assert.notEqual(code, 0);
    assert.match(output, /the release was not created/);
    box.remove('gh-create-fails');
    const command = /^ {3}\+ (gh release create .*)$/m.exec(output)[1];
    const retry = await box.exec('bash', ['-c', command]);
    assert.equal(retry.code, 0, retry.output);
    assert.match(fs.readFileSync(box.file('published-notes'), 'utf8'), /TuxThing v/);
    box.assertPublished();
  });

  test('a rerun creates the missing release without pushing again', async () => {
    const box = new Sandbox();
    box.write('gh-create-fails');
    assert.notEqual((await box.publish()).code, 0);
    box.remove('gh-create-fails');
    box.remove('log');
    const { output } = await box.publishes();
    assert.match(output, /already there from an earlier run/);
    assert.doesNotMatch(box.log(), /receive-pack/);
  });

  test('a rerun finishes when github main moved without the tag', async () => {
    const box = new Sandbox();
    await box.release(['--publish'], { input: 'n\n' });
    box.git('push', '-q', 'github', 'public:main');
    await box.publishes();
  });

  test('a rerun finishes when only the local public tag was made', async () => {
    const box = new Sandbox();
    await box.release(['--publish'], { input: 'n\n' });
    box.git('update-ref', 'refs/heads/public', 'public~1');
    await box.publishes();
  });

  test('origin refusing the push stops before github', async () => {
    const box = new Sandbox();
    box.git('push', '-q', 'origin', `:refs/tags/${tag}`);
    const hook = 'remotes/gitlab.example.test/example/tuxthing.git/hooks/pre-receive';
    box.write(hook, '#!/bin/sh\nexit 1\n');
    fs.chmodSync(box.file(hook), 0o755);
    await box.refuses(/origin did not take the push/);
  });

  test('an unfinished draft release is explained', async () => {
    const box = new Sandbox();
    box.write('github-release', 'true\n');
    await box.refuses(/unfinished draft release .*gh release delete/);
  });

  test('a finished release is not made twice', async () => {
    const box = new Sandbox();
    box.write('github-release', 'false\n');
    await box.refuses(/GitHub already has a release/);
  });

  test('refuses when GitHub cannot say whether the release exists', async () => {
    const box = new Sandbox();
    box.write('gh-down');
    await box.refuses(/cannot tell whether/);
  });
});

// ---- pipeline ----

describe('the pipeline of the tagged commit', { concurrency: 3 }, () => {
  const head = (box) => box.git('rev-parse', 'HEAD');
  const refusals = {
    'has failed': [(box) => box.pipelines(pipeline(1, 'failed', head(box))), /'failed', not passed/],
    'is still running': [(box) => box.pipelines(pipeline(1, 'running', head(box))), /'running', not passed/],
    'does not exist': [(box) => box.pipelines(), /has no pipeline/],
    'is for another commit': [(box) => box.pipelines(pipeline(1, 'success', '0'.repeat(40))), /has no pipeline/],
    'is for a branch': [(box) => box.pipelines(pipeline(1, 'success', head(box), 'main')), /has no pipeline/],
    'passed first and then failed': [(box) => box.pipelines(pipeline(1, 'success', head(box)), pipeline(2, 'failed', head(box))), /'failed', not passed/],
    'cannot be asked for': [(box) => box.remove('pipelines.json'), /could not ask GitLab/],
    'comes back as a web page': [(box) => box.write('pipelines.json', '<html>'), /not a pipeline list/],
    'comes back as an error object': [(box) => box.write('pipelines.json', '{"message":"404"}'), /not a pipeline list/],
  };
  for (const [name, [prepare, message]] of Object.entries(refusals)) {
    test(`stops the publish when it ${name}`, async () => {
      const box = new Sandbox();
      prepare(box);
      await box.refuses(message);
      assert.doesNotMatch(box.log(), /^cargo /m);
    });
  }

  test('needs a token', async () => {
    const box = new Sandbox();
    await box.refuses(/needs GITLAB_TOKEN/, box.release(['--publish', '--yes'], { env: { GITLAB_TOKEN: '' } }));
  });

  test('a tag that is not on origin is pushed there first', async () => {
    const box = new Sandbox();
    box.git('push', '-q', 'origin', `:refs/tags/${tag}`);
    const pipelines = fs.readFileSync(box.file('pipelines.json'));
    box.pipelines();
    await box.refuses(/has no pipeline/);
    assert.equal(box.origin(`refs/tags/${tag}`), box.git('rev-parse', `refs/tags/${tag}`));
    box.write('pipelines.json', pipelines);
    await box.publishes();
  });
});

// ---- the printed command ----

describe('the printed publish command', { concurrency: 3 }, () => {
  const printed = (output) => /(scripts\/release\.sh --publish .*)$/m.exec(output)[1];

  test('publishes the same files and notes once the pipeline has passed', async () => {
    const box = new Sandbox();
    box.out = box.file('out dir');
    const built = await box.release(['--artefacts']);
    assert.equal(built.code, 0, built.output);
    fs.renameSync(box.out, box.file('registry'));
    box.installer();
    fs.renameSync(box.file('out'), box.out);
    box.write('my notes.md', 'Notes by hand\n');
    const passed = fs.readFileSync(box.file('pipelines.json'));
    box.pipelines();
    const { output } = await box.refuses(/has no pipeline/, box.publish('--from-ci', '--notes', box.file('my notes.md')));
    assert.match(printed(output), /--from-ci/);
    box.write('pipelines.json', passed);
    await box.publishes(box.exec('bash', ['-c', `${printed(output)} --yes`]));
    assert.ok(fs.existsSync(box.file(`assets/${installerName()}`)));
    assert.equal(fs.readFileSync(box.file('published-notes'), 'utf8'), 'Notes by hand\n');
  });

  const stops = {
    'origin refuses the push': (box) => {
      box.git('push', '-q', 'origin', `:refs/tags/${tag}`);
      const hook = 'remotes/gitlab.example.test/example/tuxthing.git/hooks/pre-receive';
      box.write(hook, '#!/bin/sh\nexit 1\n');
      fs.chmodSync(box.file(hook), 0o755);
    },
    'the pipeline failed': (box) => box.pipelines(pipeline(1, 'failed', box.git('rev-parse', 'HEAD'))),
    'github refuses the push': (box) => {
      const hook = 'remotes/github.com/example/TuxThing.git/hooks/pre-receive';
      box.write(hook, '#!/bin/sh\nexit 1\n');
      fs.chmodSync(box.file(hook), 0o755);
    },
    'the release is not created': (box) => box.write('gh-create-fails'),
    'a draft is in the way': (box) => box.write('github-release', 'true\n'),
    'the answer is no': () => {},
  };
  for (const [name, prepare] of Object.entries(stops)) {
    test(`names the output directory when ${name}`, async () => {
      const box = new Sandbox();
      prepare(box);
      const { output } = await box.release(['--publish'], { input: name === 'the answer is no' ? 'n\n' : 'y\n' });
      const command = output.split('\n').findLast((line) => line.includes('scripts/release.sh --publish'));
      assert.ok(command?.endsWith(`scripts/release.sh --publish --out ${box.out}`), output);
    });
  }
});

// ---- personal-data scan ----

describe('the denylist', { concurrency: 3 }, () => {
  const invalid = {
    'an unmatched parenthesis': ['good\nsecretpart(x\n', 2],
    'an unmatched bracket': ['# note\n\nsecretpart[x\n', 3],
    'a trailing backslash': ['secretpart\\\n', 1],
    'a Perl group': ['(?:secretpart)\n', 1],
    'a Perl digit class': ['secretpart\\d\n', 1],
    'a trailing space': ['good\nsecretpart \n', 2],
    'an alternative that is empty': ['secretpart|\n', 1],
  };
  for (const [name, [list, line]] of Object.entries(invalid)) {
    test(`with ${name} stops the release and names only the line`, async () => {
      const box = new Sandbox();
      box.denylist(list);
      const { output } = await box.refuses(new RegExp(`line ${line} of \\.release-denylist`));
      assert.doesNotMatch(output, /secretpart/);
      assert.equal(box.log(), '');
    });
  }

  test('that is empty stops the release', async () => {
    const box = new Sandbox();
    box.denylist('# nothing\n\n');
    await box.refuses(/has no patterns/);
  });

  test('saved as UTF-16 stops the release', async () => {
    const box = new Sandbox();
    box.denylist(Buffer.from(`${word}\n`, 'utf16le'));
    await box.refuses(/NUL bytes/);
  });

  test('that is not UTF-8 stops the release', async () => {
    const box = new Sandbox();
    box.denylist(Buffer.from([0x63, 0xe9, 0x0a]));
    await box.refuses(/not UTF-8/);
  });

  test('that is missing stops the release', async () => {
    const box = new Sandbox();
    box.remove('work/.release-denylist');
    await box.refuses(/missing \.release-denylist/);
  });

  test('that cannot be read stops the release', { skip: process.getuid() === 0 }, async () => {
    const box = new Sandbox();
    fs.chmodSync(box.file('work/.release-denylist'), 0);
    await box.refuses(/not a readable file/);
  });

  test('with a byte order mark and Windows line ends still matches', async () => {
    const box = new Sandbox();
    box.write('work/docs/notes.txt', `${word}\n`);
    box.commit();
    box.denylist(`\ufeff${word}\r\n${word}2\r\n`);
    await box.refuses(/docs\/notes\.txt:1:/);
  });
});

describe('the personal-data scan', { concurrency: 3 }, () => {
  const trees = {
    'file contents': (box) => box.write('work/docs/notes.txt', `by ${word.toUpperCase()}\n`),
    'a file name': (box) => box.write(`work/docs/${word}.txt`, 'clean\n'),
    'a directory name': (box) => box.write(`work/docs/${word}/a.txt`, 'clean\n'),
    'a link target': (box) => fs.symlinkSync(`/home/${word}/x`, box.file('work/docs/link')),
    'a binary file': (box) => box.write('work/docs/a.bin', Buffer.from(`\0\0${word}\0`)),
    'UTF-16LE text': (box) => box.write('work/docs/a.bin', Buffer.from(`by ${word}`, 'utf16le')),
    'UTF-16BE text': (box) => box.write('work/docs/a.bin', Buffer.from(`by ${word}`, 'utf16le').swap16()),
    'a file left out of git archive': (box) => {
      box.write('work/docs/hidden.txt', `${word}\n`);
      box.write('work/docs/.gitattributes', 'hidden.txt export-ignore\n');
    },
  };
  for (const [name, prepare] of Object.entries(trees)) {
    test(`stops on ${name}`, async () => {
      const box = new Sandbox();
      prepare(box);
      box.commit();
      await box.refuses(/personal data found/);
      assert.doesNotMatch(box.log(), /^cargo |receive-pack/m);
    });
  }

  for (const [name, data] of Object.entries({ text: Buffer.from(`\0/home/${word}\0`), 'UTF-16 text': Buffer.from(`/home/${word}`, 'utf16le') })) {
    test(`stops on ${name} in the built binary`, async () => {
      const box = new Sandbox();
      box.write('binary', data);
      await box.refuses(/personal data found in .*linux\.tar\.gz/);
    });
  }

  test('stops on the release notes', async () => {
    const box = new Sandbox();
    box.write('notes.md', `Thanks ${word}\n`);
    await box.refuses(/personal data found in the release notes/, box.publish('--notes', box.file('notes.md')));
    assert.doesNotMatch(box.log(), /receive-pack/);
  });

  test('stops on the public identity', async () => {
    const box = new Sandbox();
    box.git('config', 'tuxthing.publicName', word);
    await box.refuses(/personal data found in the public identity/);
    assert.equal(box.log(), '');
  });

  for (const place of ['commit', 'tag']) {
    test(`stops on the public ${place}'s message`, async () => {
      const box = new Sandbox();
      const commit = box.git('commit-tree', `${tag}^{tree}`, '-p', 'public', '-m', place === 'commit' ? word : 'clean');
      box.git('update-ref', 'refs/heads/public', commit);
      box.git('tag', '-a', `public/${tag}`, '-m', place === 'tag' ? word : 'clean', commit);
      await box.refuses(/personal data found in the commit and tag metadata/);
    });
  }

  test('stops when grep fails', async () => {
    const box = new Sandbox();
    box.write('grep-fails');
    const { output } = await box.refuses(/scan of \S+ failed \(grep exit status 2\)/);
    assert.doesNotMatch(output, /no denylisted patterns in v/);
  });
});

// ---- Windows installer ----

describe('the Windows installer', { concurrency: 3 }, () => {
  test('is published with its certificate when the signature is right', async () => {
    const box = new Sandbox();
    box.installer();
    const { output } = await box.publishes();
    assert.match(output, /not scanned: the packed files inside TuxThing_/);
    for (const name of [installerName(), certificateName]) {
      assert.ok(fs.existsSync(box.file(`assets/${name}`)));
      assert.ok(fs.readFileSync(box.file('assets/SHA256SUMS'), 'utf8').includes(name));
    }
  });

  test('is refused without its certificate', async () => {
    const box = new Sandbox();
    box.installer(undefined, null);
    await box.refuses(/without TuxThing-code-signing\.cer/);
  });

  test('is refused with a certificate other than the documented one', async () => {
    const box = new Sandbox();
    const other = Buffer.from('another key');
    box.installer(`signed by sha256:${sha256(other)}`, other);
    await box.refuses(/README\.md documents/);
  });

  test('is refused when its signature does not verify', async () => {
    const box = new Sandbox();
    box.installer('not signed at all');
    await box.refuses(/does not verify against/);
  });

  for (const tool of ['osslsigncode', 'openssl']) {
    test(`is refused when ${tool} is missing`, async () => {
      const box = new Sandbox();
      box.installer();
      const bin = box.file('bin');
      fs.cpSync(path.join(root, 'bin'), bin, { recursive: true, verbatimSymlinks: true });
      fs.rmSync(path.join(bin, tool));
      await box.refuses(new RegExp(`${tool} is needed`), box.release(['--publish', '--yes'], { env: { PATH: bin } }));
    });
  }

  for (const encoding of ['latin1', 'utf16le']) {
    test(`is refused with personal data in its ${encoding} text`, async () => {
      const box = new Sandbox();
      box.installer();
      fs.appendFileSync(path.join(box.out, installerName()), Buffer.from(`\0\0C:\\Users\\${word}\\build`, encoding));
      await box.refuses(/personal data found in the readable text/);
    });
  }
});

// ---- local release ----

describe('a local release', { concurrency: 3 }, () => {
  test('runs the web tests and the Chrome 69 check, and bumps every version', async () => {
    const box = new Sandbox();
    const { code, output } = await box.release([next]);
    assert.equal(code, 0, output);
    assert.match(box.log(), /node --test web\/test\/\S+\.test\.js/);
    assert.match(box.log(), /node scripts\/check-es2018\.js/);
    assert.equal(box.git('rev-parse', `v${next}^{commit}`), box.git('rev-parse', 'HEAD'));
    assert.equal(box.origin(`refs/tags/v${next}`), '');
    const check = await box.exec('ci/release-version.sh', []);
    assert.equal(check.code, 0, check.output);
    assert.match(check.output, new RegExp(`TUXTHING_VERSION=${next}`));
  });

  for (const failure of ['web-fails', 'es2018-fails']) {
    test(`makes no commit or tag when ${failure.replace('-', ' ')}`, async () => {
      const box = new Sandbox();
      const head = box.git('rev-parse', 'HEAD');
      box.write(failure);
      assert.notEqual((await box.release([next])).code, 0);
      assert.equal(box.git('rev-parse', 'HEAD'), head);
      assert.equal(box.git('tag', '-l', `v${next}`), '');
    });
  }

  test('with --tag only bumps, commits and tags', async () => {
    const box = new Sandbox();
    const { code, output } = await box.release([next, '--tag']);
    assert.equal(code, 0, output);
    assert.match(output, new RegExp(`git push --atomic origin main v${next}`));
    assert.equal(box.git('rev-parse', `v${next}^{commit}`), box.git('rev-parse', 'HEAD'));
    assert.equal(box.origin(`refs/tags/v${next}`), '');
    assert.doesNotMatch(box.log(), /^(cargo|node) /m);
    assert.equal((await box.exec('ci/release-version.sh', [])).code, 0);
  });

  for (const [file, text, message] of [['advisory', 'rust/Cargo.toml', /ci\/cargo-deny\.sh failed/],
    ['advisory', 'desktop/src-tauri/Cargo.toml', /ci\/cargo-deny\.sh failed/], ['npm-advisory', '', /npm audit failed/]]) {
    for (const options of [['--tag'], ['--tag', '--dry-run'], []]) {
      test(`${[next, ...options].join(' ')} stops before tagging on an advisory in ${text || 'the npm packages'}`, async () => {
        const box = new Sandbox();
        const head = box.git('rev-parse', 'HEAD');
        box.write(file, text);
        const { code, output } = await box.release([next, ...options]);
        assert.notEqual(code, 0, output);
        assert.match(output, message);
        assert.equal(box.git('rev-parse', 'HEAD'), head);
        assert.equal(box.git('tag', '-l', `v${next}`), '');
      });
    }
  }

  test('with --publish reaches origin and waits for the pipeline', async () => {
    const box = new Sandbox();
    await box.refuses(/has no pipeline/, box.release([next, '--publish', '--yes']));
    assert.equal(box.origin(`refs/tags/v${next}`), box.git('rev-parse', `refs/tags/v${next}`));
    assert.equal(box.origin('refs/heads/main'), box.git('rev-parse', 'HEAD'));
  });
});

// ---- CI scripts ----

describe('the CI scripts', { concurrency: 3 }, () => {
  const artefacts = (box, env) => box.exec('ci/release-artefacts.sh', ['dist'], { env });

  test('release-artefacts says so when there is no denylist variable', async () => {
    const box = new Sandbox();
    box.remove('work/.release-denylist');
    const { code, output } = await artefacts(box);
    assert.equal(code, 0, output);
    assert.match(output, /NOT SCANNED/);
    assert.match(fs.readFileSync(box.file('work/release.env'), 'utf8'), /TUXTHING_SCANNED=false/);
  });

  test('release-artefacts scans with a valid denylist', async () => {
    const box = new Sandbox();
    box.write('list', `${word}\n`);
    const { code, output } = await artefacts(box, { RELEASE_DENYLIST: box.file('list') });
    assert.equal(code, 0, output);
    assert.doesNotMatch(output, /NOT SCANNED/);
    assert.match(fs.readFileSync(box.file('work/release.env'), 'utf8'), /TUXTHING_SCANNED=true/);
  });

  test('release-artefacts fails on an empty, missing or invalid denylist', async () => {
    const box = new Sandbox();
    box.write('empty');
    box.write('invalid', 'good\nsecretpart(\n');
    for (const [list, message] of [[box.file('empty'), /has no patterns/], ['', /not a readable file/],
      ['secretpart', /not a readable file/], [box.file('invalid'), /line 2 of the file named by RELEASE_DENYLIST/]]) {
      const { code, output } = await artefacts(box, { RELEASE_DENYLIST: list });
      assert.notEqual(code, 0, output);
      assert.match(output, message);
      assert.doesNotMatch(output, /secretpart/);
    }
  });

  test('release-artefacts fails on a hit', async () => {
    const box = new Sandbox();
    box.write('list', 'tuxthing\n');
    const { code, output } = await artefacts(box, { RELEASE_DENYLIST: box.file('list') });
    assert.notEqual(code, 0);
    assert.match(output, /personal data found/);
  });

  const installer = async (env) => {
    const box = new Sandbox();
    box.write('work/ci-out/windows/tuxthing-desktop.exe');
    box.write('work/ci-out/windows/tuxthing-x86_64-pc-windows-msvc.exe');
    const key = { WINDOWS_SIGNING_PFX: certificate.toString('base64'), WINDOWS_SIGNING_PASSWORD: 'password' };
    const { code, output } = await box.exec('ci/windows-installer.sh', ['windows'], { env: { ...key, ...env } });
    return { code, output, files: code === 0 ? fs.readdirSync(box.file('work/windows')).sort() : [] };
  };

  test('windows-installer signs on a tag', async () => {
    const { code, output, files } = await installer({ CI_COMMIT_TAG: tag });
    assert.equal(code, 0, output);
    assert.deepEqual(files, [certificateName, installerName()]);
  });

  test('windows-installer never signs without a tag, even with the key', async () => {
    const { code, output, files } = await installer({});
    assert.equal(code, 0, output);
    assert.deepEqual(files, [installerName().replace('.exe', '-unsigned.exe')]);
  });

  test('windows-installer fails on a tag without the key', async () => {
    const { code, output } = await installer({ CI_COMMIT_TAG: tag, WINDOWS_SIGNING_PFX: '', WINDOWS_SIGNING_PASSWORD: '' });
    assert.notEqual(code, 0);
    assert.match(output, /a release needs WINDOWS_SIGNING_PFX/);
  });

  for (const name of ['aur', 'aur-desktop']) {
    test(`release-version checks ${name}/PKGBUILD`, async () => {
      const box = new Sandbox();
      const file = `work/packaging/rust/${name}/PKGBUILD`;
      box.write(file, fs.readFileSync(box.file(file), 'utf8').replace(/^_tag=.*/m, '_tag=0.0.1'));
      const { code, output } = await box.exec('ci/release-version.sh', []);
      assert.notEqual(code, 0);
      assert.match(output, new RegExp(`${name}/PKGBUILD says 0\\.0\\.1`));
    });
  }
});
