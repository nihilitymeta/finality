-- A resizable terminal: more columns and rows appear as the window grows.
local CELL_W, CELL_H, BAR, PAD = 8, 16, 26, 8

-- Two windows with the same shell: one over temporary memory (/terminaldev), one over the
-- volume of the computer block the player right-clicked.
local function terminal(id: string, title: string)

-- What each player has typed and seen, by UUID: everyone has a terminal of their own.
local sessions = {}

-- All input and displayed text is valid UTF-8. Limits are in bytes, without
-- cutting through a code point. Invalid client text is ignored.
local function prefix(text, limit)
    if not utf8.len(text) then return "" end
    if #text <= limit then return text end
    local boundary = utf8.offset(text, 0, limit + 1)
    return string.sub(text, 1, boundary - 1)
end

local function suffix(text, limit)
    if #text <= limit then return text end
    local start = #text - limit + 1
    local boundary = utf8.offset(text, 0, start)
    if boundary < start then boundary = utf8.offset(text, 2, boundary) end
    return if boundary then string.sub(text, boundary) else ""
end

local function append_input(s, text)
    if type(text) ~= "string" or not utf8.len(text) then return end
    s.input = prefix(s.input .. string.gsub(text, "%c", " "), 256)
end


local function session(player)
	local s = sessions[player.uuid]
	if not s then
		s = { lines = { title, 'Type "help" and press Enter.', "" }, input = "" }
		sessions[player.uuid] = s
	end
	return s
end

horizon.on("player_leave", function(player)
	sessions[player.uuid] = nil
end)

local win = horizon.ui.window({
	id = id,
	open = false,
	pos = { 60, 60 },
	size = { 440, 280 },
	min_size = { 220, 120 },
	titlebar = false, -- the canvas draws its own
	style = { fill = "#0b0f0c", stroke = "#52d77b", stroke_width = 1, rounding = 8, padding = 0 },
})


win:canvas(function(g)
	local s = session(g.player)
	local lines, input = s.lines, s.input
	g:text(12, 5, title, { color = "#52d77b", size = 13 })
	g:text(g.width - 18, 3, "×", { color = "#52d77b", size = 17 })
	g:line(0, BAR, g.width, BAR, "#1f4d2e")

	local columns = math.max(1, (g.width - 2 * PAD) // CELL_W)
	local rows = math.max(1, (g.height - BAR - 2 * PAD) // CELL_H)
	local function row(index, text, color)
		local y = BAR + PAD + (index - 1) * CELL_H
		g:text(PAD, y, prefix(text, columns), { color = color, font = "monospace", size = 13, advance = CELL_W })
	end

	local first = math.max(1, #lines - (rows - 1) + 1)
	local used = 0
	for i = first, #lines do
		used += 1
		row(used, lines[i], "#b8f5c9")
	end
	local shown = suffix(input, math.max(1, columns - 3))
	row(used + 1, "> " .. shown, "#ffffff")
	g:rect(PAD + (2 + #shown) * CELL_W, BAR + PAD + used * CELL_H, CELL_W, CELL_H, "#52d77b")
end, {
	keyboard = true,
	drag_zones = { { 0, 0, -30, BAR } }, -- the title bar, short of the close button
})

win:on("text", function(e)
	local s = session(e.player)
	append_input(s, e.text)
	win:redraw(e.player)
end)

win:on("paste", function(e)
	local s = session(e.player)
	append_input(s, e.text)
	win:redraw(e.player)
end)

win:on("key", function(e)
	if not e.pressed then
		return
	end
	local s = session(e.player)
	local lines, input = s.lines, s.input
	if e.key == "Backspace" then
		local start = utf8.offset(input, -1)
		s.input = if start then string.sub(input, 1, start - 1) else ""
	elseif e.key == "Enter" then
		-- Clear before calling the native bridge: an error must not trap input.
		s.input = ""
		table.insert(lines, "> " .. input)
		if input == "clear" then
			table.clear(lines)
		elseif input == "exit" then
			win:close(e.player)
		elseif input ~= "" then
			local ok, reply = pcall(function()
				return if horizon.dev_terminal_run then horizon.dev_terminal_run(input) else "dev-terminal feature disabled"
			end)
			if not ok then reply = "terminal execution failed" end
			for line in string.gmatch(reply, "[^\n]+") do
				table.insert(lines, prefix(line, 512))
				if #lines > 100 then table.remove(lines, 1) end
			end
		end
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

local function reset(player)
	sessions[player.uuid] = nil
	win:open(player)
	win:redraw(player)
end

return win, reset
end

local memory = terminal("finality_terminal_dev:terminal", "developer shell (temporary files)")
local _, show_computer = terminal("finality_terminal_dev:computer", "computer shell")
horizon.on("computer_use", show_computer)

return memory
