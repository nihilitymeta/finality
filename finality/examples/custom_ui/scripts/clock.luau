-- A clock face for the world's day, scaled to whatever size the window is.
local win = horizon.ui.window({
	id = "finality_custom_ui:clock",
	title = "Day clock",
	open = false,
	pos = { 540, 60 },
	size = { 240, 270 },
	min_size = { 140, 170 },
	style = { fill = "#1d1630f0", stroke = "#ff9e64", stroke_width = 2, rounding = 18, text = "#ffd9b8" },
})

win:canvas(function(g)
	local cx, cy = g.width / 2, g.height / 2
	local r = math.min(cx, cy) - 6
	g:circle(cx, cy, r, { fill = "#2a1f47", stroke = "#ff9e64", width = 3 })
	for hour = 0, 23 do
		local a = hour / 24 * 2 * math.pi
		local inner = if hour % 6 == 0 then 0.8 else 0.9
		local dx, dy = math.sin(a), -math.cos(a)
		g:line(cx + dx * r * inner, cy + dy * r * inner, cx + dx * r * 0.96, cy + dy * r * 0.96, "#ffd9b8")
	end
	-- Tick 0 of a Minecraft day is 06:00.
	local day = ((horizon.game_time() + 6000) % 24000) / 24000
	local a = day * 2 * math.pi
	g:line(cx, cy, cx + math.sin(a) * r * 0.7, cy - math.cos(a) * r * 0.7, { color = "#7dcfff", width = 4 })
	g:circle(cx, cy, 5, "#7dcfff")
	local minutes = day * 24 * 60 // 1
	g:text(cx, cy + r * 0.3, string.format("%02d:%02d", minutes // 60, minutes % 60), { align = "center", size = r * 0.24 })
end)

local function tick()
	win:redraw() -- for whoever has it open
	horizon.after(20, tick)
end
horizon.after(20, tick)

return win
