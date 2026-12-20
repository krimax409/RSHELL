hl.monitor({ output = "", mode = "preferred", position = "0x0", scale = 1 })
hl.config({
  animations = { enabled = false },
  decoration = { blur = { enabled = true, size = 8, passes = 3, noise = 0, contrast = 1, brightness = 1, vibrancy = 0 } },
  misc = { disable_hyprland_logo = true, disable_splash_rendering = true },
  xwayland = { enabled = false }
})
hl.layer_rule({ match = { namespace = "^rshell-blur-control-on$" }, blur = true, ignore_alpha = 0.5 })
hl.layer_rule({ match = { namespace = "^rshell-start-menu$" }, blur = true, ignore_alpha = 0.5 })
