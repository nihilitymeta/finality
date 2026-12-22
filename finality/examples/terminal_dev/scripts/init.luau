-- Requires the opt-in dev-terminal feature; native shell, no player code execution.
local modkit = require("@modkit")
local terminal = require("@finality_terminal_dev/terminal")
modkit.mod("finality_terminal_dev"):command("terminaldev", 0, function(player)
    terminal:open(player)
end)
