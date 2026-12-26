// Claude Code tells its mods how much of the plan is used, and how large the context of the conversation can get. This
// one writes that down for thedott.dev, and nothing else.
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
    if (e.changed.includes('context') || e.changed.includes('promptCache')) {
      try {
        const chat = { window: e.context.window, cacheEnds: e.promptCache?.expiresAt }
        await $.fs.write({{chats}} + '/' + (await $.session.id()) + '.json', JSON.stringify(chat))
      } catch {
        // As above.
      }
    }
    return next(e)
  })
}
