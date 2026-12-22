const parent = Number(process.env.CW_PARENT)
setInterval(() => {
  if (process.ppid !== parent) process.exit(0)
}, 1500).unref()
