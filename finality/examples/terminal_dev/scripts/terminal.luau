-- A resizable terminal: more columns and rows appear as the window grows.
local CELL_W, CELL_H, BAR, PAD = 8, 16, 26, 8

-- Two windows: a small test shell over temporary memory (/terminaldev), and the screen of the
-- computer block the player right-clicked. The server keeps that screen; it arrives as text, and
-- its last line is the prompt.
local function terminal(id: string, title: string, computer: boolean)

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
    s.input = prefix(s.input .. string.gsub(text, "%c", " "), 1000)
end


local function session(player)
	local s = sessions[player.uuid]
	if not s then
		s = { lines = { title, 'Type "help" and press Enter.', "" }, input = "", prompt = "> ", history = {}, at = 0 }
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

	-- Long lines continue on the next row.
	local shown = {}
	local function wrap(text)
		repeat
			local part = prefix(text, columns)
			if part == "" and text ~= "" then break end
			table.insert(shown, part)
			text = string.sub(text, #part + 1)
		until text == ""
	end
	for i = math.max(1, #lines - rows), #lines do
		wrap(lines[i])
	end
	wrap(s.prompt .. input)
	local first = math.max(1, #shown - rows + 1)
	for i = first, #shown do
		row(i - first + 1, shown[i], if i == #shown then "#ffffff" else "#b8f5c9")
	end
	local used = #shown - first
	g:rect(PAD + (utf8.len(shown[#shown]) or 0) * CELL_W, BAR + PAD + used * CELL_H, CELL_W, CELL_H, "#52d77b")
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
	-- A computer takes pasted lines one by one; the last one waits for Enter.
	local pasted = string.split(string.gsub(e.text, "\r\n?", "\n"), "\n")
	local last = table.remove(pasted) or ""
	if computer and utf8.len(e.text) then
		for _, line in pasted do
			pcall(horizon.dev_terminal_run, s.input .. line)
			s.input = ""
		end
		append_input(s, last)
	else
		append_input(s, e.text)
	end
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
	elseif e.key == "Up" or e.key == "Down" then
		s.at = math.clamp(s.at + (if e.key == "Up" then 1 else -1), 0, #s.history)
		s.input = if s.at == 0 then "" else s.history[#s.history - s.at + 1]
	elseif e.key == "C" and e.ctrl and computer then
		s.input = ""
		pcall(horizon.dev_terminal_run, "\3")
	elseif e.key == "D" and e.ctrl and computer then
		if input == "" then pcall(horizon.dev_terminal_run, "\4") end
	elseif e.key == "Enter" then
		-- Clear before calling the native bridge: an error must not trap input.
		s.input = ""
		s.at = 0
		if input ~= "" and s.history[#s.history] ~= input then
			table.insert(s.history, input)
			if #s.history > 50 then table.remove(s.history, 1) end
		end
		if not computer then table.insert(lines, "> " .. input) end
		if input == "exit" then
			win:close(e.player)
		elseif input == "clear" and not computer then
			table.clear(lines)
		elseif input ~= "" or computer then
			local ok, reply = pcall(function()
				return if horizon.dev_terminal_run then horizon.dev_terminal_run(input) else "dev-terminal feature disabled"
			end)
			if not ok then reply = "terminal execution failed" end
			for line in string.gmatch(reply, "[^\n]+") do
				table.insert(lines, prefix(line, 512))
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

-- Show a computer's screen, for whoever has its window open.
local function show(player, screen)
	local s = session(player)
	s.lines = string.split(screen, "\n")
	s.prompt = table.remove(s.lines) or ""
	win:redraw(player)
end

return win, function(player, screen)
	local before = sessions[player.uuid]
	sessions[player.uuid] = nil
	if before then session(player).history = before.history end
	win:open(player)
	show(player, screen)
end, show
end

local memory = terminal("finality_terminal_dev:terminal", "developer shell (temporary files)", false)
local window, open_computer, show_computer = terminal("finality_terminal_dev:computer", "computer", true)
horizon.on("computer_use", open_computer)
horizon.on("computer_screen", show_computer)
horizon.on("computer_close", function(player) window:close(player) end)

return memory
