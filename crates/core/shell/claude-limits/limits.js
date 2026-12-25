// Claude Code tells its mods how much of the plan is used. This one writes that down for thedott.dev, and nothing else.
export function register(on) {
  on('session.measure', async ($, e, next) => {
    // Numbers that haven’t changed may be older than what another conversation has written.
    if (e.changed.includes('rateLimits') && e.rateLimits.length > 0) {
      try {
        await $.fs.write({{file}}, JSON.stringify({ limits: e.rateLimits }))
      } catch {
        // Claude Code must not be disturbed. The numbers are missing until the next time.
      }
    }
    return next(e)
  })
}
