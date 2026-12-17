use pumpkin_command::argument_types::FromStringReader;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::particle::Particle;
use pumpkin_data::translation;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_protocol::codec::item_stack_seralizer::ItemStackSerializer;
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_protocol::ser::NetworkWriteExt;
use pumpkin_util::identifier::Identifier;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::text::TextComponent;
use pumpkin_util::version::JavaMinecraftVersion;
use pumpkin_world::block::BlockStateCodec;

use crate::command::CommandSource;
use crate::command::argument_types::argument_type::{ArgumentType, JavaClientArgumentType};
use crate::command::argument_types::nbt::NbtCompoundArgumentType;
use crate::command::context::command_context::CommandContext;
use crate::command::errors::command_syntax_error::CommandSyntaxError;
use crate::command::errors::error_types::CommandErrorType;
use crate::command::string_reader::StringReader;
use crate::command::suggestion::suggestions::{Suggestions, SuggestionsBuilder};

const ERROR_UNKNOWN_PARTICLE: CommandErrorType<1> = CommandErrorType::new(
    translation::java::PARTICLE_NOTFOUND,
    translation::bedrock::COMMANDS_PARTICLE_NOTFOUND,
);
static ERROR_INVALID_OPTIONS: CommandErrorType<1> = CommandErrorType::new(
    translation::java::PARTICLE_INVALIDOPTIONS,
    translation::java::PARTICLE_INVALIDOPTIONS,
);

/// A particle with its options as the client reads them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParticleOptions {
    pub particle: Particle,
    pub data: Vec<u8>,
}

/// A particle id, followed by its options as SNBT if the type has any.
pub struct ParticleArgumentType;

impl ParticleArgumentType {
    pub fn get<'a>(
        context: &'a CommandContext,
        name: &str,
    ) -> Result<&'a ParticleOptions, CommandSyntaxError> {
        context.get_argument(name)
    }
}

impl ArgumentType<CommandSource> for ParticleArgumentType {
    type Item = ParticleOptions;

    fn parse(&self, reader: &mut StringReader) -> Result<Self::Item, CommandSyntaxError> {
        let id = Identifier::from_reader(reader)?;
        let particle = Some(&id)
            .filter(|id| id.namespace() == "minecraft")
            .and_then(|id| Particle::from_name(id.path()))
            .ok_or_else(|| {
                ERROR_UNKNOWN_PARTICLE.create(reader, TextComponent::text(id.to_string()))
            })?;
        let options = if reader.peek() == Some('{') {
            ArgumentType::<CommandSource>::parse(&NbtCompoundArgumentType, reader)?
        } else {
            NbtCompound::new()
        };
        let data = Options(&options).encode(particle).map_err(|message| {
            ERROR_INVALID_OPTIONS.create_without_context(TextComponent::text(message))
        })?;
        Ok(ParticleOptions { particle, data })
    }

    fn client_side_parser(&self) -> JavaClientArgumentType {
        JavaClientArgumentType::Particle
    }

    fn list_suggestions(
        &self,
        _context: &CommandContext,
        builder: SuggestionsBuilder,
    ) -> Suggestions {
        let ids = (0..)
            .map_while(Particle::from_id)
            .map(|particle| format!("minecraft:{}", particle.to_name()));
        builder.filter_and_suggest_iter(ids).build()
    }

    fn examples(&self) -> Vec<String> {
        crate::examples!("foo", "foo:bar", "particle{foo:bar}")
    }
}

/// Whether the client expects options after the id of `particle`. Without them it cannot read
/// the packet and disconnects.
#[must_use]
pub const fn needs_options(particle: Particle) -> bool {
    matches!(
        particle,
        Particle::Block
            | Particle::BlockMarker
            | Particle::FallingDust
            | Particle::DustPillar
            | Particle::BlockCrumble
            | Particle::Geyser
            | Particle::GeyserPlume
            | Particle::GeyserBase
            | Particle::GeyserPoof
            | Particle::DragonBreath
            | Particle::Dust
            | Particle::DustColorTransition
            | Particle::Effect
            | Particle::InstantEffect
            | Particle::EntityEffect
            | Particle::TintedLeaves
            | Particle::Flash
            | Particle::SculkCharge
            | Particle::Item
            | Particle::Vibration
            | Particle::Trail
            | Particle::Shriek
    )
}

/// Reads the fields of the `ParticleOptions` codecs.
struct Options<'a>(&'a NbtCompound);

type Field<T> = Result<T, String>;

impl Options<'_> {
    fn encode(&self, particle: Particle) -> Field<Vec<u8>> {
        let mut data = Vec::new();
        let written = match particle {
            Particle::Block
            | Particle::BlockMarker
            | Particle::FallingDust
            | Particle::DustPillar
            | Particle::BlockCrumble => {
                let state = BlockStateCodec::state_from_nbt(self.get("block_state")?)
                    .ok_or_else(|| self.invalid("block_state"))?;
                data.write_var_int(&VarInt(i32::from(state.as_u16())))
            }
            Particle::Geyser | Particle::GeyserPlume => {
                data.write_i32_be(self.positive("water_blocks")?)
            }
            Particle::GeyserBase | Particle::GeyserPoof => data
                .write_i32_be(self.positive("water_blocks")?)
                .and(data.write_f32_be(self.float("burst_impulse_base")?)),
            Particle::DragonBreath => data.write_f32_be(self.float_or("power", 1.0)?),
            Particle::Dust => data
                .write_i32_be(self.color("color", 3)?)
                .and(data.write_f32_be(self.scale()?)),
            Particle::DustColorTransition => data
                .write_i32_be(self.color("from_color", 3)?)
                .and(data.write_i32_be(self.color("to_color", 3)?))
                .and(data.write_f32_be(self.scale()?)),
            Particle::Effect | Particle::InstantEffect => {
                let color = if self.0.get("color").is_some() {
                    self.color("color", 3)?
                } else {
                    -1
                };
                data.write_i32_be(color)
                    .and(data.write_f32_be(self.float_or("power", 1.0)?))
            }
            Particle::EntityEffect | Particle::TintedLeaves | Particle::Flash => {
                data.write_i32_be(self.color("color", 4)?)
            }
            Particle::SculkCharge => data.write_f32_be(self.float("roll")?),
            Particle::Item => {
                let stack = ItemStack::read_item_stack_template(self.get("item")?)
                    .ok_or_else(|| self.invalid("item"))?;
                ItemStackSerializer::from(stack)
                    .write_template0(&mut data, &JavaMinecraftVersion::V_26_3)
            }
            Particle::Vibration => {
                let destination = self.block_destination()?;
                // The id of `BlockPositionSource`.
                data.write_var_int(&VarInt(0))
                    .and(data.write_i64_be(destination.as_long()))
                    .and(data.write_var_int(&VarInt(self.int("arrival_in_ticks")?)))
            }
            Particle::Trail => {
                let target = self.numbers("target", 3)?;
                for coordinate in target {
                    data.write_f64_be(coordinate)
                        .map_err(|error| error.to_string())?;
                }
                data.write_i32_be(self.color("color", 3)?)
                    .and(data.write_var_int(&VarInt(self.positive("duration")?)))
            }
            Particle::Shriek => data.write_var_int(&VarInt(self.int("delay")?)),
            _ => Ok(()),
        };
        written.map_err(|error| error.to_string())?;
        Ok(data)
    }

    fn get(&self, key: &str) -> Field<&NbtTag> {
        self.0
            .get(key)
            .ok_or_else(|| format!("No key {key} in MapLike[{}]", self.0))
    }

    fn invalid(&self, key: &str) -> String {
        let value = self.0.get(key).map(ToString::to_string);
        format!("Invalid {key}: {}", value.unwrap_or_default())
    }

    fn int(&self, key: &str) -> Field<i32> {
        let value = self.get(key)?;
        value
            .as_numeric_int()
            .ok_or_else(|| format!("Not a number: {value}"))
    }

    fn positive(&self, key: &str) -> Field<i32> {
        let value = self.int(key)?;
        if value > 0 {
            Ok(value)
        } else {
            Err(format!("Value must be positive: {value}"))
        }
    }

    fn float(&self, key: &str) -> Field<f32> {
        let value = self.get(key)?;
        value
            .as_numeric_float()
            .ok_or_else(|| format!("Not a number: {value}"))
    }

    fn float_or(&self, key: &str, default: f32) -> Field<f32> {
        if self.0.get(key).is_some() {
            self.float(key)
        } else {
            Ok(default)
        }
    }

    fn scale(&self) -> Field<f32> {
        let scale = self.float("scale")?;
        if (0.01..=4.0).contains(&scale) {
            Ok(scale)
        } else {
            let scale = pumpkin_nbt::snbt::java_float(scale);
            Err(format!("Value must be within range [0.01;4.0]: {scale}"))
        }
    }

    fn numbers(&self, key: &str, count: usize) -> Field<Vec<f64>> {
        let value = self.get(key)?;
        let numbers: Option<Vec<f64>> = match value {
            NbtTag::List(list) => list.iter().map(NbtTag::as_numeric_double).collect(),
            NbtTag::IntArray(array) => Some(array.iter().map(|v| f64::from(*v)).collect()),
            _ => None,
        };
        let numbers = numbers.ok_or_else(|| format!("Not a list: {value}"))?;
        if numbers.len() == count {
            Ok(numbers)
        } else {
            Err(format!("Input is not a list of {count} elements"))
        }
    }

    /// A packed colour, or its red, green, blue and (if there are 4 `channels`) alpha.
    fn color(&self, key: &str, channels: usize) -> Field<i32> {
        if let Some(packed) = self.get(key)?.as_numeric_int() {
            return Ok(packed);
        }
        let channels: Vec<i32> = self
            .numbers(key, channels)?
            .into_iter()
            .map(|channel| (channel as f32 * 255.0).floor() as i32 & 0xFF)
            .collect();
        let alpha = channels.get(3).copied().unwrap_or(0xFF);
        Ok(alpha << 24 | channels[0] << 16 | channels[1] << 8 | channels[2])
    }

    fn block_destination(&self) -> Field<BlockPos> {
        let destination = self
            .get("destination")?
            .extract_compound()
            .ok_or_else(|| self.invalid("destination"))?;
        let options = Options(destination);
        let kind = options.get("type")?.extract_string().unwrap_or_default();
        match kind.strip_prefix("minecraft:").unwrap_or(kind) {
            "block" => {
                let pos = options.numbers("pos", 3)?;
                Ok(BlockPos(Vector3::new(
                    pos[0] as i32,
                    pos[1] as i32,
                    pos[2] as i32,
                )))
            }
            "entity" => Err("Entity position sources are not allowed".to_owned()),
            _ => Err(options.invalid("type")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ArgumentType, CommandSource, ParticleArgumentType, StringReader};

    #[test]
    fn particles_with_options_are_known() {
        use super::{NbtCompound, Options, Particle, needs_options};

        for particle in (0..).map_while(Particle::from_id) {
            let encoded = Options(&NbtCompound::new()).encode(particle);
            assert_eq!(
                needs_options(particle),
                encoded.is_err() || encoded.is_ok_and(|data| !data.is_empty()),
                "{}",
                particle.to_name()
            );
        }
    }

    fn data(input: &str) -> Option<Vec<u8>> {
        let mut reader = StringReader::new(input);
        ArgumentType::<CommandSource>::parse(&ParticleArgumentType, &mut reader)
            .ok()
            .map(|options| options.data)
    }

    #[test]
    fn options_are_written_for_the_client() {
        assert_eq!(data("minecraft:flame"), Some(vec![]));
        assert_eq!(
            data("dust{color:[1.0f,0.0f,0.5f],scale:1}"),
            Some(vec![0xFF, 0xFF, 0x00, 0x7F, 0x3F, 0x80, 0, 0])
        );
        assert_eq!(data("entity_effect{color:16}"), Some(vec![0, 0, 0, 16]));
        assert_eq!(data("shriek{delay:3}"), Some(vec![3]));
        assert_eq!(
            data("block{block_state:\"minecraft:stone\"}"),
            Some(vec![1])
        );
        assert_eq!(data("effect").map(|data| data.len()), Some(8));
    }

    #[test]
    fn missing_and_wrong_options_are_refused() {
        for input in [
            "dust",
            "dust{color:[1,0],scale:1}",
            "dust{color:1,scale:5}",
            "block{block_state:\"minecraft:nothing\"}",
            "shriek{delay:\"a\"}",
            "vibration{destination:{type:\"entity\"},arrival_in_ticks:1}",
            "other:flame",
        ] {
            assert_eq!(data(input), None, "{input}");
        }
    }
}
