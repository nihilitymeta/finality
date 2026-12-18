-- Right-click any entity while holding the Finality Inspector Stick to open
-- the egui /data NBT inspector panel for that entity.
horizon.on("entity_interact", function(_dim, mob, _player, held)
  if held and held.item == "finality_inspector_stick:inspector_stick" then
    horizon.inspect_entity(mob.id, mob.kind)
  end
end)
