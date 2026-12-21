local modkit = require("@modkit")
local M = modkit.mod("finality_custom_ui")

local terminal = require("@finality_custom_ui/terminal")
local clock = require("@finality_custom_ui/clock")

M:command("uidemo", 0, function(player)
	terminal:open(player)
	clock:open(player)
end)
