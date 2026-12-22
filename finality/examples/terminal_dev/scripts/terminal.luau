-- A resizable terminal: more columns and rows appear as the window grows.
local CELL_W, CELL_H, BAR, PAD = 8, 16, 26, 8

-- What each player has typed and seen, by UUID: everyone has a terminal of their own.
local sessions = {}

local function session(player)
	local s = sessions[player.uuid]
	if not s then
		s = { lines = { "Developer UI terminal (no shell)", 'Type "help" and press Enter.', "" }, input = "" }
		sessions[player.uuid] = s
	end
	return s
end

horizon.on("player_leave", function(player)
	sessions[player.uuid] = nil
end)

local win = horizon.ui.window({
	id = "finality_terminal_dev:terminal",
	open = false,
	pos = { 60, 60 },
	size = { 440, 280 },
	min_size = { 220, 120 },
	titlebar = false, -- the canvas draws its own
	style = { fill = "#0b0f0c", stroke = "#52d77b", stroke_width = 1, rounding = 8, padding = 0 },
})

local commands = {
	help = function()
		return "commands: help, players, time, clear, exit (no shell)"
	end,
	players = function()
		local names = {}
		for _, player in horizon.players() do
			table.insert(names, player.name)
		end
		return `{#names} online: {table.concat(names, ", ")}`
	end,
	time = function()
		return `game time {horizon.game_time()}`
	end,
	clear = function(player)
		table.clear(session(player).lines)
		return nil
	end,
	exit = function(player)
		win:close(player)
		return nil
	end,
}

win:canvas(function(g)
	local s = session(g.player)
	local lines, input = s.lines, s.input
	g:text(12, 5, "developer terminal (UI only)", { color = "#52d77b", size = 13 })
	g:text(g.width - 18, 3, "×", { color = "#52d77b", size = 17 })
	g:line(0, BAR, g.width, BAR, "#1f4d2e")

	local columns = math.max(1, (g.width - 2 * PAD) // CELL_W)
	local rows = math.max(1, (g.height - BAR - 2 * PAD) // CELL_H)
	local function row(index, text, color)
		local y = BAR + PAD + (index - 1) * CELL_H
		g:text(PAD, y, string.sub(text, 1, columns), { color = color, font = "monospace", size = 13, advance = CELL_W })
	end

	local first = math.max(1, #lines - (rows - 1) + 1)
	local used = 0
	for i = first, #lines do
		used += 1
		row(used, lines[i], "#b8f5c9")
	end
	local shown = string.sub(input, -math.max(1, columns - 3))
	row(used + 1, "> " .. shown, "#ffffff")
	g:rect(PAD + (2 + #shown) * CELL_W, BAR + PAD + used * CELL_H, CELL_W, CELL_H, "#52d77b")
end, {
	keyboard = true,
	drag_zones = { { 0, 0, -30, BAR } }, -- the title bar, short of the close button
})

win:on("text", function(e)
	local s = session(e.player)
	s.input = string.sub(s.input .. string.gsub(e.text, "%c", " "), 1, 256)
	win:redraw(e.player)
end)

win:on("paste", function(e)
	local s = session(e.player)
	s.input = string.sub(s.input .. string.gsub(e.text, "%c", " "), 1, 256)
	win:redraw(e.player)
end)

win:on("key", function(e)
	if not e.pressed then
		return
	end
	local s = session(e.player)
	local lines, input = s.lines, s.input
	if e.key == "Backspace" then
		s.input = string.sub(input, 1, -2)
	elseif e.key == "Enter" then
		table.insert(lines, "> " .. input)
		local run = commands[input]
		local reply = if run then run(e.player) elseif input == "" then nil else `unknown command "{input}"`
		if reply then
			table.insert(lines, reply)
		end
		s.input = ""
		while #lines > 100 do
			table.remove(lines, 1)
		end
	else
		return
	end
	win:redraw(e.player)
end)

win:on("click", function(e)
	if e.y < BAR and e.x > e.width - 30 then
		win:close(e.player)
	end
end)

return win
