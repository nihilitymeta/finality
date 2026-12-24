-- Requires the opt-in dev-terminal feature; native shell, no player code execution.
local modkit = require("@modkit")
local terminal = require("@finality_terminal_dev/terminal")
modkit.mod("finality_terminal_dev"):command("terminaldev", 4, function(player)
    terminal:open(player)
end)
-- The window of developer computers, in builds with dev-computer-fixture.
require("@finality_terminal_dev/computer")
