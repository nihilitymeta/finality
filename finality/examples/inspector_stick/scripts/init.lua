-- Right-click any entity while holding the Finality Inspector Stick to open
-- the egui /data NBT inspector panel for that entity.
local last_open = {}
horizon.on("entity_interact", function(_dim, mob, player, held)
  if held and held.item == "finality_inspector_stick:inspector_stick" then
    local now = horizon.ticks()
    local prev = last_open[mob.id]
    if prev and (now - prev) < 10 then
      return
    end
    last_open[mob.id] = now
    horizon.inspect_entity(mob.id, mob.kind, player)
  end
end)
