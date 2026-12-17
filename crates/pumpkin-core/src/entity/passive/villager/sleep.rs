use pumpkin_data::HorizontalFacingExt;
use pumpkin_data::block_properties::{HorizontalFacing, WhiteBedLikeProperties};
use pumpkin_data::entity::EntityPose;
use pumpkin_data::tag::{Block as BlockTag, Taggable};
use pumpkin_data::tracked_data;
use pumpkin_data::{Block, BlockState};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::math::wrap_degrees;

use crate::block::blocks::bed::BedBlock;
use crate::entity::EntityBase;
use crate::entity::ai::brain::memory::types;

use super::VillagerEntity;

const ADJUST_HEIGHT: f64 = 0.125;
const STAND_UP_HEIGHT: f64 = 0.1;

impl VillagerEntity {
    #[must_use]
    pub fn is_sleeping(&self) -> bool {
        self.get_entity().sleeping_bed_pos.load().is_some()
    }

    pub(crate) fn is_sleeping_in(&self, bed_pos: BlockPos) -> bool {
        self.get_entity().sleeping_bed_pos.load() == Some(bed_pos)
    }

    pub fn start_sleeping(&self, bed_pos: BlockPos) -> bool {
        let entity = self.get_entity();
        let world = entity.world.load();
        let (block, state) = world.get_block_and_state(&bed_pos);
        if !block.has_tag(&BlockTag::MINECRAFT_BEDS) {
            return false;
        }
        let Some(height) = get_sleep_height(state) else {
            return false;
        };

        // The brain defers this action, so the bed can be claimed after its first check.
        if self.is_sleeping() || WhiteBedLikeProperties::from_state_id(state.id).occupied {
            return false;
        }

        entity.set_pose(EntityPose::Sleeping);
        if entity.pose.load() != EntityPose::Sleeping {
            return false;
        }

        if !BedBlock::try_occupy(&world, block, &bed_pos) {
            entity.set_pose(EntityPose::Standing);
            return false;
        }

        entity.set_pos(bed_pos.to_f64().add_raw(0.0, height + ADJUST_HEIGHT, 0.0));
        entity.set_synced_data(tracked_data::villager::SLEEPING_POS_ID, Some(bed_pos));
        entity.set_velocity(Vector3::default());
        entity.sleeping_bed_pos.store(Some(bed_pos));
        entity.sync_bedrock_sleep();
        true
    }

    pub(super) fn bedrock_sleep_transform(&self) -> Option<(Vector3<f64>, f32)> {
        let entity = self.get_entity();
        let bed_pos = entity.bedrock_sleeping_bed_pos()?;
        let world = entity.world.load();
        let (block, state) = world.get_block_and_state(&bed_pos);
        if !block.has_tag(&BlockTag::MINECRAFT_BEDS) {
            return None;
        }
        let facing = WhiteBedLikeProperties::from_state_id(state.id).facing;
        // Bedrock's villager sleep animation anchors halfway down the bed and uses head yaw.
        let direction = facing.to_block_direction().to_offset();
        let position = bed_pos.to_f64().add_raw(
            -0.5 * f64::from(direction.x),
            get_sleep_height(state)? + ADJUST_HEIGHT,
            -0.5 * f64::from(direction.z),
        );
        let head_yaw = match facing {
            HorizontalFacing::North => 0.0,
            HorizontalFacing::East => 90.0,
            HorizontalFacing::South => 180.0,
            HorizontalFacing::West => 270.0,
        };
        Some((position, head_yaw))
    }

    pub fn stop_sleeping(&self) {
        let world = self.get_entity().world.load();
        let bed_pos = self.get_entity().sleeping_bed_pos.swap(None);
        if let Some(bed_pos) = bed_pos
            && let Some(state_id) = world.get_block_state_id_if_loaded(&bed_pos)
        {
            let block = Block::from_state_id(state_id);
            if block.has_tag(&BlockTag::MINECRAFT_BEDS) {
                BedBlock::set_occupied(false, &world, block, &bed_pos, state_id);

                let facing = WhiteBedLikeProperties::from_state_id(state_id)
                    .facing
                    .to_block_direction();
                let stand_up = BedBlock::find_stand_up_position(
                    self.get_entity().entity_type,
                    &world,
                    &bed_pos,
                    facing,
                    self.get_entity().yaw.load(),
                )
                .unwrap_or_else(|| bed_pos.up().to_f64().add_raw(0.0, STAND_UP_HEIGHT, 0.0));
                let look_direction = bed_pos.to_f64().sub(&stand_up).normalize();
                let yaw = wrap_degrees(
                    look_direction.z.atan2(look_direction.x).to_degrees() as f32 - 90.0,
                );
                self.get_entity().set_pos(stand_up);
                self.get_entity().set_rotation(yaw, 0.0);
            }
        }

        let position = self.get_entity().pos.load();
        self.get_entity().set_pose(EntityPose::Standing);
        self.get_entity().set_pos(position);
        self.get_entity()
            .set_synced_data(tracked_data::villager::SLEEPING_POS_ID, None::<BlockPos>);
        if bed_pos.is_some() {
            self.get_entity().sync_bedrock_sleep();
        }
    }

    pub fn wake_up(&self) {
        self.stop_sleeping();
        let time = self
            .get_entity()
            .world
            .load()
            .level_time
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .world_age;
        self.mob_entity
            .with_brain(self, |brain| brain.set(types::LAST_WOKEN, time));
    }

    #[must_use]
    pub fn check_bed_exists(&self) -> bool {
        let Some(bed_pos) = self.get_entity().sleeping_bed_pos.load() else {
            return false;
        };
        let world = self.get_entity().world.load();
        let (block, state) = world.get_block_and_state(&bed_pos);
        block.has_tag(&BlockTag::MINECRAFT_BEDS) && get_sleep_height(state).is_some()
    }
}

fn get_sleep_height(state: &BlockState) -> Option<f64> {
    state
        .get_block_collision_shapes()
        .map(|shape| shape.max.y)
        .reduce(f64::max)
}

#[cfg(test)]
mod tests {
    use pumpkin_data::{block_properties::BedPart, entity::EntityType};
    use pumpkin_util::math::vector2::Vector2;
    use pumpkin_world::{chunk::ChunkData, world::BlockFlags};

    use super::*;
    use crate::entity::{Entity, ai::test_support};

    #[tokio::test]
    async fn bedrock_villager_sleep_follows_all_four_bed_directions()
    -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let world = test_support::world(&folder);
        world
            .level
            .loaded_chunks
            .insert(Vector2::new(0, 0), ChunkData::empty_sync(0, 0));
        let bed = BlockPos::new(8, 64, 8);
        let block = &Block::WHITE_BED;
        let villager = VillagerEntity::new(Entity::new(
            world.clone(),
            bed.to_f64(),
            &EntityType::VILLAGER,
        ));

        for (facing, x, z, yaw) in [
            (HorizontalFacing::North, 8.5, 9.0, 0.0f32),
            (HorizontalFacing::East, 8.0, 8.5, 90.0),
            (HorizontalFacing::South, 8.5, 8.0, 180.0),
            (HorizontalFacing::West, 9.0, 8.5, 270.0),
        ] {
            let mut properties = WhiteBedLikeProperties::from_state_id(block.default_state.id);
            properties.part = BedPart::Head;
            properties.facing = facing;
            world.set_block_state(&bed, properties.to_state_id(block), BlockFlags::empty());
            villager.get_entity().set_rotation(37.0, -13.0);

            assert!(villager.start_sleeping(bed));
            assert!(!villager.start_sleeping(bed));
            assert!(villager.is_sleeping_in(bed));
            assert!(!villager.is_sleeping_in(bed.east()));
            let (position, head_yaw) = villager.bedrock_sleep_transform().unwrap();
            assert_eq!(position, Vector3::new(x, 64.6875, z));
            assert_eq!(head_yaw.to_bits(), yaw.to_bits());
            // An entity move during sleep must not displace the rendered pose.
            villager
                .get_entity()
                .set_pos(position.add_raw(0.2, 0.0, 0.1));
            let (after_move, _) = villager.bedrock_sleep_transform().unwrap();
            assert_eq!(after_move, position);
            villager.stop_sleeping();
            assert!(villager.bedrock_sleep_transform().is_none());
        }
        Ok(())
    }
}
