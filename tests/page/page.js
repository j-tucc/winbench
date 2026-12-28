// Something that moves, and that remembers which keys were pressed.
window.keys = []
addEventListener('keydown', (e) => e.isTrusted && keys.push(e.code))
addEventListener('mousedown', (e) => e.isTrusted && keys.push('mouse ' + e.clientX + ' ' + e.clientY))
const c = document.getElementById('c').getContext('2d')
requestAnimationFrame(function draw(now) {
  c.fillStyle = `hsl(${(now / 20) % 360} 70% 50%)`
  c.fillRect(0, 0, 400, 300)
  requestAnimationFrame(draw)
})
