-- Live check for collective reports (issue #2). Cows join one herd, one of
-- them witnesses danger at a fixed point far from the pen and shares it, and
-- the herd hears and relays it. Every change to a cow's own memory is logged
-- as one parseable line, so a save/reopen can be compared line by line.
-- Copy finality/examples/herding/memory.luau next to this file first.
local kit = require("@modkit")
local Memory = require("@finality_reports_live/memory")

local SUBJECT = vector.create(0.5, 64, 70.5) -- not where any cow stands
local GROUP, KEY = "herd", "reports-live"
local booted = {} -- per process: the VM restarts on a reload, so this does too

local function describe(state, now)
    local out = {}
    for _, r in ipairs(Memory.recall(state, now, {})) do
        table.insert(out, string.format("%s/%s/%s/h%d/t%d/%d,%d,%d",
            r.provenance, if r.origin then string.sub(r.origin, 1, 8) else "-",
            r.incident or "-", r.hops or -1, r.tick, r.x, r.y, r.z))
    end
    table.sort(out)
    return #out, table.concat(out, ";")
end

local function step(mob)
    local now = horizon.ticks()
    local id = mob:social_id()
    mob:set_group(GROUP, KEY)
    local data = mob.data
    if data.rl == nil then
        -- halfLife 100: a report fades in ~430 ticks, long enough to save and reopen.
        data.rl = {memory = Memory.new({halfLife = 100}), first = now}
    end
    local rl = data.rl
    local memory = rl.memory

    for _, call in ipairs(mob:signals("danger")) do
        local record, is_new = Memory.observe_report(memory, now, call,
            {dimension = mob.dimension})
        if record and is_new then
            local onward = Memory.report_for(memory, now, record, {origin = id})
            if onward then
                mob:emit_signal("danger", {group = GROUP, radius = 24, report = onward})
            end
        end
    end

    -- The cow with the lowest social ID among its visible herd saw the danger.
    if not rl.shared and now - rl.first >= 60 then
        local herd = mob:group_neighbors(GROUP, 24)
        -- Wait until the whole pen is visible so every cow elects the same witness.
        if herd and herd.count >= 4 then
            local lowest = true
            for _, peer in ipairs(herd.members) do
                if peer.social_id and peer.social_id < id then lowest = false end
            end
            if lowest then
                rl.shared = true
                local record = Memory.observe(memory, now, {
                    sense = "sight", kind = "danger", tick = now - 2,
                    position = SUBJECT, dimension = mob.dimension, danger = true,
                })
                local report = record and Memory.report_for(memory, now, record, {origin = id})
                local sent = report ~= nil and mob:emit_signal("danger",
                    {group = GROUP, radius = 6, report = report})
                horizon.log(string.format("RL|witness|cow=%s|now=%d|sent=%s|caller=%d,%d,%d",
                    string.sub(id, 1, 8), now, tostring(sent),
                    mob.position.x, mob.position.y, mob.position.z))
            end
        end
    end

    local count, text = describe(memory, now)
    if not booted[id] or rl.logged ~= text then
        horizon.log(string.format("RL|%s|cow=%s|now=%d|n=%d|%s",
            if booted[id] then "change" else "boot", string.sub(id, 1, 8), now, count, text))
        booted[id] = true
        rl.logged = text
    end
end

kit.mod("finality_reports_live"):entity("minecraft:cow"):goals({{1, kit.Goal({
    name = "reports_live", flags = {"look"},
    can_use = function(self, mob)
        step(mob)
        return false -- observe only; never take over the cow
    end,
})}})
