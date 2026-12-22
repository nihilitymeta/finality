-- Developer-only UI fixture. This does not connect to a shell or computer.
local modkit = require("@modkit")
local terminal = require("@finality_terminal_dev/terminal")
modkit.mod("finality_terminal_dev"):command("terminaldev", 0, function(player)
    terminal:open(player)
end)
