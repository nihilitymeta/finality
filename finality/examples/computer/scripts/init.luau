-- A computer block. The engine runs the computer, keeps its disk and takes the keys; this mod
-- brings the block (data/) and draws the window.
local COMPUTER = "finality_example_computer:computer"
local CELL_W, CELL_H, BAR, PAD = 8, 16, 26, 8
local BUTTONS = 84 -- lock and close
local GREEN, TEXT = "#52d77b", "#b8f5c9"

-- What each player sees, by UUID.
local screens = {}

local win = horizon.ui.window({
	id = COMPUTER,
	open = false,
	pos = { 60, 40 },
	size = { 656, 426 }, -- 80 columns, 24 rows
	min_size = { 240, 130 },
	titlebar = false, -- the canvas draws its own
	style = { fill = "#0b0f0c", stroke = GREEN, stroke_width = 1, rounding = 8, padding = 0 },
})

win:canvas(function(g)
	g:text(12, 5, "computer", { color = GREEN, size = 13 })
	g:text(g.width - 18, 3, "×", { color = GREEN, size = 17 })
	g:line(0, BAR, g.width, BAR, "#1f4d2e")
	local screen = screens[g.player.uuid]
	if not screen then
		return
	end
	if screen.may_lock then
		local text = if screen.locked then "unlock" else "lock"
		g:text(g.width - 78, 5, text, { color = GREEN, size = 13 })
	end
	for index, row in screen.rows or {} do
		local y = BAR + PAD + (index - 1) * CELL_H
		for _, span in row do
			local x = PAD + span.at * CELL_W
			if span.background then
				g:rect(x, y, span.width * CELL_W, CELL_H, { fill = span.background })
			end
			g:text(x, y, span.text, {
				color = span.color or TEXT,
				font = "monospace",
				size = 13,
				advance = CELL_W,
			})
		end
	end
	local cursor = screen.cursor
	if cursor then
		g:rect(PAD + cursor.column * CELL_W, BAR + PAD + cursor.row * CELL_H, CELL_W, CELL_H, { fill = "#52d77b90" })
	end
end, {
	keyboard = true,
	capture_escape = true, -- Vim needs it; F8 gives the keyboard back to the game
	drag_zones = { { 0, 0, -BUTTONS, BAR } }, -- the title bar, short of the buttons
})

win:on("click", function(e)
	if e.y < BAR and e.x > e.width - 30 then
		win:close(e.player)
	elseif e.y < BAR and e.x > e.width - BUTTONS then
		local screen = screens[e.player.uuid]
		if screen and screen.may_lock then
			horizon.computer_lock(e.player, not screen.locked)
		end
	end
end)

local function show(player, screen)
	screens[player.uuid] = screen
	win:redraw(player)
end
horizon.computer(COMPUTER, {
	window = win,
	cell = { CELL_W, CELL_H },
	inset = { PAD, BAR + PAD, PAD, PAD },
})
horizon.on("computer_use", function(player, screen)
	win:open(player)
	show(player, screen)
end, COMPUTER)
horizon.on("computer_screen", show, COMPUTER)
horizon.on("computer_close", function(player)
	win:close(player)
end, COMPUTER)
horizon.on("player_leave", function(player)
	screens[player.uuid] = nil
end)
