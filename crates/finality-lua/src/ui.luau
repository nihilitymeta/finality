-- `horizon.ui`: windows a mod styles and draws itself, on top of the same operations as
-- `horizon.panel`. Loaded by `runtime.rs`, which passes in the operation emitter.
local emit, on_action, log = ...

local ui = {}

-- Drawing ---------------------------------------------------------------------------------

local Canvas = {}
Canvas.__index = Canvas

local function add(g, op, options)
	local item = if options then table.clone(options) else {}
	for key, value in op do
		item[key] = value
	end
	table.insert(g._ops, item)
end

-- A shape's look is a fill colour or a table of options.
local function shape(style)
	return if type(style) == "string" then { fill = style } else style
end

local function line(style)
	return if type(style) == "string" then { color = style } else style
end

function Canvas.rect(g, x, y, w, h, style)
	add(g, { op = "rect", x = x, y = y, w = w, h = h }, shape(style))
end

function Canvas.circle(g, x, y, r, style)
	add(g, { op = "circle", x = x, y = y, r = r }, shape(style))
end

function Canvas.line(g, x1, y1, x2, y2, style)
	add(g, { op = "path", points = { { x1, y1 }, { x2, y2 } } }, line(style))
end

function Canvas.path(g, points, style)
	add(g, { op = "path", points = points }, line(style))
end

function Canvas.text(g, x, y, text, options)
	add(g, { op = "text", x = x, y = y, text = tostring(text) }, line(options))
end

function Canvas.image(g, x, y, w, h, image, options)
	add(g, { op = "image", x = x, y = y, w = w, h = h, image = image }, options)
end

function Canvas.clip(g, x, y, w, h)
	add(g, { op = "clip", x = x, y = y, w = w, h = h })
end

function Canvas.unclip(g)
	add(g, { op = "unclip" })
end

-- Windows ---------------------------------------------------------------------------------

local Window = {}
Window.__index = Window

-- Names used by `horizon.ui` for fields the panel schema spells differently.
local RENAMED = { pos = "default_pos", size = "default_size", dock = "docked" }
local EVENTS = {}
for _, name in
	{
		"click",
		"mouse_down",
		"mouse_up",
		"mouse_move",
		"scroll",
		"key",
		"text",
		"paste",
		"move",
		"resize",
		"minimize",
		"restore",
		"close",
		"action",
	}
do
	EVENTS[name] = true
end

local function send(win)
	local spec = { op = "upsert", window_events = true }
	for key, value in win._spec do
		spec[RENAMED[key] or key] = value
	end
	spec.title = spec.title or spec.id
	local elements = table.clone(spec.elements or {})
	if win._canvas then
		table.insert(elements, win._canvas)
	end
	spec.elements = elements
	emit(spec)
end

local function fire(win, name, event)
	for _, callback in win._listeners[name] or {} do
		local ok, err = pcall(callback, event)
		if not ok then
			log(`[ui] window {win.id}, {name}: {err}`)
		end
	end
end

local function handle(win, action)
	local kind, value = action.kind, action.value or {}
	if kind == "canvas_resize" then
		win.width, win.height = value.width, value.height
		win:redraw()
	elseif kind == "close" then
		win.is_open = false
		fire(win, "close", {})
	elseif string.sub(kind, 1, 7) == "canvas_" then
		fire(win, string.sub(kind, 8), value)
	elseif string.sub(kind, 1, 7) == "window_" then
		fire(win, string.sub(kind, 8), value)
	else
		fire(win, "action", action)
	end
end

--- Declares a window. Declaring the same id again replaces it.
function ui.window(spec)
	assert(type(spec) == "table" and type(spec.id) == "string", "horizon.ui.window needs a table with an `id`")
	local win = setmetatable({
		id = spec.id,
		is_open = spec.open ~= false,
		_spec = table.clone(spec),
		_listeners = {},
	}, Window)
	on_action(spec.id, function(action)
		handle(win, action)
	end)
	send(win)
	emit({ op = "sync", id = win.id })
	return win
end

--- Draws the window's contents with `draw(g)`: now, on every resize, and on `redraw()`.
function Window.canvas(win, draw, options)
	assert(type(draw) == "function", "win:canvas needs a draw function")
	local canvas = if options then table.clone(options) else {}
	canvas.type = "canvas"
	canvas.id = "canvas"
	win._canvas = canvas
	win._draw = draw
	send(win)
	emit({ op = "sync", id = win.id })
	return win
end

function Window.redraw(win)
	-- Until the window has been shown there is no size to draw for; its first size event draws.
	if not win._draw or not win.width or win._drawing then
		return
	end
	local g = setmetatable({ width = win.width, height = win.height, _ops = {} }, Canvas)
	win._drawing = true
	local ok, err = pcall(win._draw, g)
	win._drawing = false
	if not ok then
		log(`[ui] window {win.id}, draw: {err}`)
		g:unclip()
		g:rect(0, 0, g.width, g.height, "#300a0af0")
		g:text(8, 8, tostring(err), { color = "#ff8080", font = "monospace", size = 12, wrap = g.width - 16 })
	end
	emit({ op = "set_canvas", id = win.id, canvas = "canvas", draw = g._ops })
end

function Window.on(win, name, callback)
	assert(EVENTS[name], `unknown window event "{name}"`)
	assert(type(callback) == "function", "win:on needs a callback")
	win._listeners[name] = win._listeners[name] or {}
	table.insert(win._listeners[name], callback)
	return win
end

--- Changes any field of the declaration except `id`, `open`, `pos` and `size`.
function Window.set(win, changes)
	for key, value in changes do
		assert(
			key ~= "id" and key ~= "open" and key ~= "pos" and key ~= "size",
			`win:set can't change "{key}"; use the window's own methods`
		)
		win._spec[key] = value
	end
	send(win)
end

function Window.open(win)
	win.is_open = true
	emit({ op = "set_open", id = win.id, open = true })
end

function Window.close(win)
	win.is_open = false
	emit({ op = "set_open", id = win.id, open = false })
end

function Window.toggle(win)
	if win.is_open then
		win:close()
	else
		win:open()
	end
end

function Window.remove(win)
	win.is_open = false
	emit({ op = "remove", id = win.id })
end

function Window.set_pos(win, x, y)
	emit({ op = "set_rect", id = win.id, pos = { x, y } })
end

function Window.set_size(win, width, height)
	emit({ op = "set_rect", id = win.id, size = { width, height } })
end

function Window.focus(win)
	emit({ op = "focus", id = win.id })
end

function Window.minimize(win)
	emit({ op = "set_minimized", id = win.id, minimized = true })
end

function Window.restore(win)
	emit({ op = "set_minimized", id = win.id, minimized = false })
end

return ui
