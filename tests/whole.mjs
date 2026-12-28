// Runs both programs on this computer, with the real Chrome, and looks at everything that comes back.
//   cargo build && node tests/whole.mjs
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { copyFile, mkdir, mkdtemp, readFile, readdir, rm, writeFile } from 'node:fs/promises'
import { createServer } from 'node:http'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

const here = import.meta.dirname, end = process.platform === 'win32' ? '.exe' : ''
const built = (name) => join(here, '..', 'target', process.env.PROFILE ?? 'debug', name + end)
const folder = await mkdtemp(join(tmpdir(), 'winbench-'))
const server = createServer(async (ask, answer) => {
  const file = new URL(ask.url, 'http://x').pathname.slice(1) || 'index.html'
  if (!['index.html', 'page.js'].includes(file)) return void answer.writeHead(404).end()
  answer.writeHead(200, { 'content-type': file.endsWith('.js') ? 'text/javascript' : 'text/html' }).end(await readFile(join(here, 'page', file)))
}).listen(0, '127.0.0.1')
await new Promise((done) => server.once('listening', done))

/** Do something with an agent of its own, a code for it, and a way to call the command. */
async function withAgent(name, port, more, act) {
  const own = join(folder, name)
  const agent = spawn(built('winbench'), ['--here', '--pair', '--folder', join(own, 'agent'), '--port', port, ...more], { stdio: ['ignore', 'pipe', 'inherit'] })
  const control = (words, typed = '', who = 'controller', where = ['--address', `127.0.0.1:${port}`]) =>
    new Promise((done) => {
      const child = spawn(built('winbenchctl'), ['--folder', join(own, who), ...where, ...words])
      let out = '', said = ''
      child.stdout.on('data', (d) => (out += d))
      child.stderr.on('data', (d) => (said += d))
      child.stdin.end(typed)
      child.on('close', (code) => done({ code, out, said }))
    })
  try {
    const code = await new Promise((done, failed) => {
      let text = ''
      agent.stdout.on('data', (d) => (text += d).includes('\n') && done(text.trim()))
      agent.once('exit', (code) => failed(Error(`The agent ended (${code})`)))
    })
    assert.match(code, /^\d{4} \d{4}$/)
    await new Promise((done) => setTimeout(done, 1000))
    await act({ own, control, code })
  } finally {
    agent.kill()
  }
}

/** Who may do what. */
const pairing = () => withAgent('pairing', 47910, [], async ({ own, control, code }) => {
  const found = control(['find'], '', 'finder', [])
  const wrong = code.replace(/\d$/, (d) => (Number(d) + 1) % 10)
  const refused = await control(['pair'], wrong + '\n', 'stranger')
  assert.equal(refused.code, 1, refused.said)
  assert.match(refused.said, /the code is wrong/)

  const paired = await control(['pair'], code + '\n')
  assert.equal(paired.code, 0, paired.said)
  // The code was for one computer.
  assert.match((await control(['pair'], code + '\n', 'stranger')).said, /no code works now/)

  // Somebody who knows where the agent is, and who it is, but is not paired.
  await mkdir(join(own, 'other'))
  await copyFile(join(own, 'controller', 'paired.json'), join(own, 'other', 'paired.json'))
  const stranger = await control(['info'], '', 'other')
  assert.equal(stranger.code, 1)
  assert.match(stranger.said, /not paired/)

  const info = await control(['info'])
  assert.equal(info.code, 0, info.said)
  console.log(info.out)
  assert.match((await found).out, /:47910\tWinbench \d/)
})

/** What a job gives, and what happens when it goes wrong. */
const running = () => withAgent('running', 47912, ['--unlisted'], async ({ own, control, code }) => {
  assert.equal((await control(['pair'], code + '\n')).code, 0)
  const run = (job) => control(['run', job, '--port', server.address().port, '--out', join(own, 'pictures')])
  const file = join(here, 'page', 'job.json')
  const [ran, second] = await Promise.all([run(file), new Promise((done) => setTimeout(done, 1500)).then(() => run(file))])
  assert.equal(ran.code, 0, ran.said + ran.out)
  assert.match(second.said, /is running/)
  const { runs } = JSON.parse(ran.out)
  console.log(JSON.stringify(runs.map(({ result, ...run }) => ({ ...run, result: { ...result, frames: result.frames.length } })), null, 1))
  assert.deepEqual(runs.map((run) => [run.cold, run.result.before]), [[true, null], [false, 'yes']])
  for (const { result, page, problems, load_ms, profile_bytes, profile_parts } of runs) {
    assert.ok(profile_bytes > 0 && profile_bytes < 60e6 && profile_parts.length > 1, `${profile_bytes} ${JSON.stringify(profile_parts)}`)
    assert.ok(!profile_parts.some((part) => /optimization_guide/.test(part.name)))
    assert.deepEqual(result.keys, ['KeyW', 'mouse 40 50'])
    assert.match(result.refused, /no such key/)
    assert.deepEqual([result.secure, result.gpu, result.query, result.frames.length], [true, true, '?first', 60])
    assert.deepEqual([page.width, page.height, page.visible], [900, 600, true])
    assert.ok(problems.includes('on purpose') && load_ms > 0)
  }
  assert.equal((await readdir(join(own, 'pictures'))).length, 2)

  const job = JSON.parse(await readFile(file, 'utf8'))
  const changed = async (change) => {
    await writeFile(join(own, 'job.json'), JSON.stringify({ ...job, ...change }))
    return run(join(own, 'job.json'))
  }
  const thrown = await changed({ script: 'throw Error("oh no")' })
  assert.equal(thrown.code, 1)
  assert.match(thrown.said, /oh no/)
  const slow = await changed({ script: 'await new Promise(() => {})', timeout: 10 })
  assert.match(slow.said, /longer than 10 s/)
  // Nothing is left of the profiles, and the agent is free again.
  assert.deepEqual(await readdir(join(own, 'agent', 'profiles')), [])
  const { busy, kept } = JSON.parse((await control(['info'])).out)
  assert.equal(busy, false)
  assert.deepEqual(kept.map((one) => one.name).sort(), ['identity.json', 'paired.json', 'profiles', 'winbench.log'])
  assert.equal(kept.find((one) => one.name === 'profiles').bytes, 0)
})

try {
  const ended = await Promise.allSettled([pairing(), running()])
  for (const { reason } of ended) if (reason) console.error(reason)
  if (ended.some((one) => one.status === 'rejected')) process.exitCode = 1
  else console.log('All is well.')
} finally {
  server.close()
  await rm(folder, { recursive: true, force: true, maxRetries: 10 })
}
