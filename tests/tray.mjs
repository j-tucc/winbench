// Starts Winbench on Windows as it starts when somebody logs in, and looks whether it stays and answers.
// It takes the place of an installed Winbench, so it runs only on a machine that is thrown away.
import assert from 'node:assert/strict'
import { execFileSync, spawn, spawnSync } from 'node:child_process'
import { copyFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'

assert.ok(process.env.CI && process.platform === 'win32', 'This is for CI on Windows only')
const built = (name) => join(import.meta.dirname, '..', 'target', process.env.PROFILE ?? 'debug', name + '.exe')
const folder = join(process.env.LOCALAPPDATA, 'Winbench'), program = join(folder, 'winbench.exe')
const pause = (ms) => new Promise((done) => setTimeout(done, ms))
const log = () => readFileSync(join(folder, 'winbench.log'), 'utf8')
mkdirSync(folder, { recursive: true })
copyFileSync(built('winbench'), program)
// What the version before leaves behind.
writeFileSync(join(folder, 'winbench.old'), '')

const first = spawn(program, { stdio: 'ignore' })
await pause(6000)
assert.equal(first.exitCode, null, 'It ended: ' + log())
assert.ok(!existsSync(join(folder, 'winbench.old')), 'The old version is still there')
const found = spawnSync(built('winbenchctl'), ['--folder', join(process.env.RUNNER_TEMP, 'finder'), 'find'], { encoding: 'utf8' })
assert.match(found.stdout, /:47810\tWinbench \d/, found.stderr)

// After an update, the new one waits until the old one has gone, and then takes over.
const second = spawn(program, ['--after-update'], { stdio: 'ignore' })
await pause(1500)
assert.equal(second.exitCode, null)
first.kill()
await pause(5000)
assert.equal(second.exitCode, null, 'The second ended: ' + log())
assert.equal(log().match(/listens on port 47810/g).length, 2, log())
assert.doesNotMatch(log(), /did not change|can't be reached/)
second.kill()
console.log(log())
console.log(execFileSync(built('winbench'), ['--version'], { encoding: 'utf8' }))
