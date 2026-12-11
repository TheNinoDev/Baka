//! Roblox environment simulation for the analysis runtime.
//!
//! The simulation covers the data model, instances, signals, tasks and the
//! service surface that scripts commonly touch. It is deliberately local and
//! deterministic: there is no network, no filesystem, no real rendering and no
//! game engine. Anything that cannot be reproduced is reported through
//! Interp::note_simulated instead of being silently invented.

use crate::error::*;
use crate::interp::Interp;
use crate::trace::TraceKind;
use crate::value::*;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

pub struct Task {
    pub delay: f64,
    pub seq: u64,
    pub func: Value,
    pub args: Vec<Value>,
}

pub struct World {
    pub clock: f64,
    pub mts: BTreeMap<String, TableRef>,
    pub game: Option<InstanceRef>,
    pub workspace: Option<InstanceRef>,
    pub script: Option<InstanceRef>,
    pub camera: Option<InstanceRef>,
    pub services: BTreeMap<String, InstanceRef>,
    pub next_instance: u64,
    pub tasks: Vec<Task>,
    pub task_seq: u64,
    pub conn_seq: u64,
    pub instance_values: BTreeMap<u64, Value>,
    pub signal_values: BTreeMap<usize, Value>,
    pub enum_values: BTreeMap<String, Value>,
    pub data_stores: BTreeMap<String, Value>,
}

impl World {
    pub fn new() -> World {
        World {
            clock: 0.0,
            mts: BTreeMap::new(),
            game: None,
            workspace: None,
            script: None,
            camera: None,
            services: BTreeMap::new(),
            next_instance: 100,
            tasks: Vec::new(),
            task_seq: 0,
            conn_seq: 1,
            instance_values: BTreeMap::new(),
            signal_values: BTreeMap::new(),
            enum_values: BTreeMap::new(),
            data_stores: BTreeMap::new(),
        }
    }

    pub fn pop_task(&mut self) -> Option<Task> {
        if self.tasks.is_empty() {
            return None;
        }
        let mut best = 0usize;
        for (idx, t) in self.tasks.iter().enumerate() {
            let bt = &self.tasks[best];
            if t.delay < bt.delay || (t.delay == bt.delay && t.seq < bt.seq) {
                best = idx;
            }
        }
        Some(self.tasks.remove(best))
    }

    pub fn schedule(&mut self, delay: f64, func: Value, args: Vec<Value>) {
        let seq = self.task_seq;
        self.task_seq += 1;
        self.tasks.push(Task { delay: self.clock + delay.max(0.0), seq, func, args });
    }

    pub fn new_instance(&mut self, class: &str, name: &str) -> InstanceRef {
        let id = self.next_instance;
        self.next_instance += 1;
        Instance::new(id, class, name)
    }
}

// ---------------------------------------------------------------------------
// Installation
// ---------------------------------------------------------------------------

const SERVICE_NAMES: &[&str] = &[
    "Players", "ReplicatedFirst", "ReplicatedStorage", "ServerScriptService",
    "ServerStorage", "StarterGui", "StarterPack", "StarterPlayer", "Lighting",
    "RunService", "TweenService", "HttpService", "CollectionService", "Debris",
    "Teams", "SoundService", "Chat", "TextChatService", "MarketplaceService",
    "UserInputService", "ContextActionService", "PathfindingService",
    "PhysicsService", "SocialService", "TeleportService", "BadgeService",
    "DataStoreService", "MessagingService", "MemoryStoreService", "CoreGui",
    "ContentProvider", "GroupService", "LocalizationService", "PolicyService",
    "ProximityPromptService", "Selection", "Studio", "VRService",
];

pub fn install(i: &mut Interp) {
    crate::roblox_data::install(i);

    let game = i.world.borrow_mut().new_instance("DataModel", "Game");
    let workspace = i.world.borrow_mut().new_instance("Workspace", "Workspace");
    Instance::set_parent(&workspace, Some(&game));
    let script = i.world.borrow_mut().new_instance("Script", "Script");
    Instance::set_parent(&script, Some(&workspace));
    i.world.borrow_mut().game = Some(game.clone());
    i.world.borrow_mut().workspace = Some(workspace.clone());
    i.world.borrow_mut().script = Some(script.clone());
    i.world.borrow_mut().services.insert("Workspace".into(), workspace.clone());

    for name in SERVICE_NAMES {
        let inst = i.world.borrow_mut().new_instance(name, name);
        Instance::set_parent(&inst, Some(&game));
        i.world.borrow_mut().services.insert(name.to_string(), inst);
    }

    let mt = i.table_ref(vec![]);
    i.register_in(&mt, "__tostring", instance_tostring);
    i.world.borrow_mut().mts.insert("Instance".into(), mt);

    let enum_mt = i.table_ref(vec![]);
    i.register_in(&enum_mt, "__tostring", enum_tostring);
    i.world.borrow_mut().mts.insert("EnumItem".into(), enum_mt);

    let sig_mt = i.table_ref(vec![]);
    i.register_in(&sig_mt, "__tostring", signal_tostring);
    i.world.borrow_mut().mts.insert("RBXScriptSignal".into(), sig_mt);

    let conn_mt = i.table_ref(vec![]);
    i.register_in(&conn_mt, "__tostring", connection_tostring);
    i.world.borrow_mut().mts.insert("RBXScriptConnection".into(), conn_mt);

    let game_value = instance_value(i, &game);
    let workspace_value = instance_value(i, &workspace);
    let script_value = instance_value(i, &script);
    i.set_global("game", game_value);
    i.set_global("workspace", workspace_value.clone());
    i.set_global("Workspace", workspace_value);
    i.set_global("script", script_value);
    i.set_global("shared", Value::table());

    let instance_lib = i.table_ref(vec![]);
    i.register_in(&instance_lib, "new", rb_instance_new);
    i.register_in(&instance_lib, "fromExisting", rb_instance_from_existing);
    i.set_global("Instance", Value::Table(instance_lib));

    let ray_lib = i.table_ref(vec![]);
    i.register_in(&ray_lib, "new", rb_ray_new);
    i.set_global("Ray", Value::Table(ray_lib));

    let enum_value = enum_root(i);
    i.set_global("Enum", enum_value);

    let task_lib = i.table_ref(vec![]);
    i.register_in(&task_lib, "spawn", rb_task_spawn);
    i.register_in(&task_lib, "defer", rb_task_defer);
    i.register_in(&task_lib, "delay", rb_task_delay);
    i.register_in(&task_lib, "wait", rb_task_wait);
    i.register_in(&task_lib, "cancel", rb_task_cancel);
    i.register_in(&task_lib, "synchronize", rb_task_noop);
    i.register_in(&task_lib, "desynchronize", rb_task_noop);
    i.set_global("task", Value::Table(task_lib));

    i.register("wait", rb_wait);
    i.register("spawn", rb_spawn);
    i.register("delay", rb_delay);
    i.register("tick", rb_tick);
    i.register("time", rb_time);
    i.register("elapsedTime", rb_time);
    i.register("typeof", rb_typeof);
    i.register("warn", rb_warn);
    i.register("printidentity", rb_printidentity);
    i.register("settings", rb_settings);
    i.register("UserSettings", rb_settings);
    i.register("version", rb_version);
    i.register("getgenv", rb_getgenv);
    i.register("getrenv", rb_getgenv);
    i.register("getreg", rb_getreg);
    i.register("getgc", rb_empty_table);
    i.register("getinstances", rb_getinstances);
    i.register("cloneref", rb_cloneref);
}

// ---------------------------------------------------------------------------
// Instance values and identity
// ---------------------------------------------------------------------------

pub(crate) fn instance_value(i: &mut Interp, inst: &InstanceRef) -> Value {
    let id = inst.borrow().id;
    if let Some(v) = i.world.borrow_mut().instance_values.get(&id) {
        return v.clone();
    }
    let mt = i.world.borrow_mut().mts.get("Instance").cloned();
    let value = Value::UserData(Rc::new(UserData {
        kind: UserDataKind::Instance(inst.clone()),
        metatable: RefCell::new(mt),
    }));
    i.world.borrow_mut().instance_values.insert(id, value.clone());
    value
}

fn as_instance(v: &Value) -> Option<InstanceRef> {
    match v {
        Value::UserData(u) => match &u.kind {
            UserDataKind::Instance(inst) => Some(inst.clone()),
            _ => None,
        },
        _ => None,
    }
}

fn parent_value(i: &mut Interp, inst: &InstanceRef) -> Value {
    let parent = inst.borrow().parent.as_ref().and_then(|w| w.upgrade());
    match parent {
        Some(p) => instance_value(i, &p),
        None => Value::Nil,
    }
}

fn children_of(i: &mut Interp, inst: &InstanceRef) -> Value {
    let kids: Vec<InstanceRef> = inst.borrow().children.clone();
    let mut table = Table::new();
    for (n, child) in kids.iter().enumerate() {
        table.set_int(n as i64 + 1, instance_value(i, child));
    }
    Value::Table(Rc::new(RefCell::new(table)))
}

fn descendants_of(i: &mut Interp, inst: &InstanceRef) -> Value {
    let mut out: Vec<InstanceRef> = Vec::new();
    let mut stack: Vec<InstanceRef> = inst.borrow().children.iter().cloned().rev().collect();
    while let Some(child) = stack.pop() {
        out.push(child.clone());
        for c in child.borrow().children.iter().rev() {
            stack.push(c.clone());
        }
    }
    let mut table = Table::new();
    for (n, child) in out.iter().enumerate() {
        table.set_int(n as i64 + 1, instance_value(i, child));
    }
    Value::Table(Rc::new(RefCell::new(table)))
}

fn child_named(inst: &InstanceRef, name: &str) -> Option<InstanceRef> {
    inst.borrow().children.iter().find(|c| c.borrow().name == name).cloned()
}

fn descendant_named(inst: &InstanceRef, name: &str) -> Option<InstanceRef> {
    let mut stack: Vec<InstanceRef> = inst.borrow().children.iter().cloned().rev().collect();
    while let Some(child) = stack.pop() {
        if child.borrow().name == name {
            return Some(child);
        }
        for c in child.borrow().children.iter().rev() {
            stack.push(c.clone());
        }
    }
    None
}

fn first_of_class(inst: &InstanceRef, class: &str, recursive: bool) -> Option<InstanceRef> {
    for child in inst.borrow().children.clone() {
        if is_a(&child.borrow().class, class) {
            return Some(child);
        }
        if recursive {
            if let Some(found) = first_of_class(&child, class, true) {
                return Some(found);
            }
        }
    }
    None
}

fn first_which_is_a(inst: &InstanceRef, class: &str, recursive: bool) -> Option<InstanceRef> {
    first_of_class(inst, class, recursive)
}

fn is_a(class: &str, target: &str) -> bool {
    let mut cur = class.to_string();
    for _ in 0..32 {
        if cur == target {
            return true;
        }
        match superclass(&cur) {
            Some(s) => cur = s.to_string(),
            None => return false,
        }
    }
    false
}

fn superclass(class: &str) -> Option<&'static str> {
    Some(match class {
        "Instance" => return None,
        "PVInstance" => "Instance",
        "BasePart" => "PVInstance",
        "Part" | "WedgePart" | "CornerWedgePart" | "MeshPart" | "TrussPart" | "Seat"
        | "SpawnLocation" | "UnionOperation" | "NegateOperation" | "PartOperation"
        | "Terrain" | "Platform" => "BasePart",
        "Model" => "PVInstance",
        "WorldRoot" => "Instance",
        "Workspace" => "WorldRoot",
        "DataModel" => "Instance",
        "LuaSourceContainer" => "Instance",
        "BaseScript" => "LuaSourceContainer",
        "Script" | "LocalScript" | "ModuleScript" | "CoreScript" => "BaseScript",
        "GuiBase2d" => "Instance",
        "LayerCollector" => "GuiBase2d",
        "ScreenGui" | "SurfaceGui" | "BillboardGui" => "LayerCollector",
        "GuiObject" => "GuiBase2d",
        "GuiButton" => "GuiObject",
        "TextButton" | "ImageButton" => "GuiButton",
        "TextLabel" | "ImageLabel" | "TextBox" | "Frame" | "ScrollingFrame" | "ViewportFrame"
        | "CanvasGroup" | "VideoFrame" => "GuiObject",
        "ValueBase" => "Instance",
        "IntValue" | "NumberValue" | "StringValue" | "BoolValue" | "ObjectValue"
        | "CFrameValue" | "Vector3Value" | "Color3Value" | "BrickColorValue" | "RayValue"
        | "NumberSequenceValue" | "ColorSequenceValue" | "NumberRangeValue" => "ValueBase",
        "BackpackItem" => "Instance",
        "Tool" | "HopperBin" => "BackpackItem",
        "Attachment" => "Instance",
        "Bone" => "Attachment",
        "Texture" | "Decal" | "SurfaceAppearance" => "Instance",
        "Player" | "Players" | "Backpack" | "PlayerGui" | "PlayerScripts" | "StarterGear" => "Instance",
        "Humanoid" | "Animator" | "AnimationController" | "Camera" | "Lighting" | "Sound"
        | "ClickDetector" | "ProximityPrompt" | "Highlight" | "Beam" | "Trail"
        | "ParticleEmitter" | "RemoteEvent" | "RemoteFunction" | "UnreliableRemoteEvent"
        | "BindableEvent" | "BindableFunction" | "Folder" | "Configuration" | "Team" | "Teams"
        | "SoundService" | "TweenService" | "HttpService" | "CollectionService" | "Debris"
        | "RunService" | "UserInputService" | "ContextActionService" | "PathfindingService"
        | "PhysicsService" | "SocialService" | "TeleportService" | "BadgeService"
        | "DataStoreService" | "MessagingService" | "MemoryStoreService" | "ContentProvider"
        | "GroupService" | "LocalizationService" | "PolicyService" | "ProximityPromptService"
        | "Selection" | "Studio" | "VRService" | "MarketplaceService" | "Chat"
        | "TextChatService" | "StarterGui" | "StarterPack" | "StarterPlayer"
        | "ReplicatedFirst" | "ReplicatedStorage" | "ServerScriptService" | "ServerStorage"
        | "CoreGui" | "Animation" | "Sky" | "Atmosphere" | "Clouds" | "PointLight"
        | "SpotLight" | "SurfaceLight" | "UIGridLayout" | "UIListLayout" | "UIPadding"
        | "UICorner" | "UIStroke" | "UIScale" | "UIAspectRatioConstraint"
        | "UISizeConstraint" | "UITextSizeConstraint" => "Instance",
        _ => "Instance",
    })
}

fn full_name(inst: &InstanceRef) -> String {
    let mut parts = vec![inst.borrow().name.clone()];
    let mut cur = inst.borrow().parent.as_ref().and_then(|w| w.upgrade());
    let mut guard = 0;
    while let Some(p) = cur {
        // The DataModel is the implicit root; Roblox does not include it in
        // GetFullName, so Workspace.Part is reported instead of Game.Workspace.Part.
        if p.borrow().class != "DataModel" {
            parts.push(p.borrow().name.clone());
        }
        cur = p.borrow().parent.as_ref().and_then(|w| w.upgrade());
        guard += 1;
        if guard > 64 {
            break;
        }
    }
    parts.reverse();
    parts.join(".")
}

// ---------------------------------------------------------------------------
// Property access
// ---------------------------------------------------------------------------

fn read_prop(i: &mut Interp, inst: &InstanceRef, name: &str) -> Option<Value> {
    match name {
        "Name" => Some(Value::from_str(&inst.borrow().name)),
        "ClassName" => Some(Value::from_str(&inst.borrow().class)),
        "Parent" => Some(parent_value(i, inst)),
        "Children" => Some(children_of(i, inst)),
        _ => {
            let stored = inst.borrow().props.get(name).cloned();
            if stored.is_some() {
                return stored;
            }
            let class = inst.borrow().class.clone();
            if class == "DataModel" {
                let svc = i.world.borrow_mut().services.get(name).cloned();
                if let Some(svc) = svc {
                    return Some(instance_value(i, &svc));
                }
            }
            default_prop(i, &class, name)
        }
    }
}

fn prop_kind(class: &str, name: &str) -> &'static str {
    if is_a(class, "BasePart") {
        match name {
            "Position" | "Size" | "Orientation" | "Velocity" | "AssemblyLinearVelocity"
            | "AssemblyAngularVelocity" | "RotVelocity" | "MoveDirection" => return "Vector3",
            "CFrame" => return "CFrame",
            "Color" => return "Color3",
            "Anchored" | "CanCollide" | "CanTouch" | "CanQuery" | "CastShadow" | "Locked"
            | "Massless" => return "boolean",
            "CustomPhysicalProperties" => return "PhysicalProperties",
            "Transparency" | "Reflectance" => return "number",
            "Material" => return "EnumMaterial",
            "BrickColor" => return "BrickColor",
            _ => {}
        }
    }
    if is_a(class, "GuiObject") {
        match name {
            "Size" | "Position" => return "UDim2",
            "AnchorPoint" => return "Vector2",
            "BackgroundColor3" | "TextColor3" | "TextStrokeColor3" | "ImageColor3" => return "Color3",
            "Visible" | "ClipsDescendants" | "TextScaled" | "TextWrapped" | "TextTruncate" => return "boolean",
            "BackgroundTransparency" | "TextTransparency" | "ImageTransparency" | "TextSize"
            | "Rotation" | "BorderSizePixel" | "ZIndex" | "LayoutOrder" => return "number",
            "Text" | "Image" => return "string",
            "Font" => return "EnumFont",
            "FontFace" => return "Font",
            "SliceCenter" => return "Rect",
            "ImageRectOffset" | "ImageRectSize" => return "Vector2",
            "SliceScale" => return "number",
            _ => {}
        }
        if is_a(class, "GuiButton") && name == "AutoButtonColor" {
            return "boolean";
        }
    }
    if class == "Beam" || class == "Trail" {
        match name {
            "Color" => return "ColorSequence",
            "Transparency" => return "NumberSequence",
            _ => {}
        }
    }
    if class == "ParticleEmitter" {
        match name {
            "Color" => return "ColorSequence",
            "Size" | "Transparency" | "Squash" => return "NumberSequence",
            "Lifetime" | "Rotation" | "Speed" => return "NumberRange",
            _ => {}
        }
    }
    match name {
        "Archivable" | "Enabled" | "Looped" | "Playing" | "RequiresHandle" | "CanBeDropped"
        | "AlwaysOnTop" | "ResetOnSpawn" | "IgnoreGuiInset" | "GlobalShadows" | "StreamingEnabled"
        | "Disabled" | "AutoLocalize" | "ClipsDescendants" | "Active" | "Resettable" => return "boolean",
        "Health" | "MaxHealth" | "WalkSpeed" | "JumpPower" | "JumpHeight" | "HipHeight"
        | "Brightness" | "ClockTime" | "FogEnd" | "FogStart" | "FieldOfView" | "Volume"
        | "PlaybackSpeed" | "TimePosition" | "MaxActivationDistance" | "HoldDuration" | "Rate"
        | "Width0" | "Width1" | "ExposureCompensation" | "EnvironmentDiffuseScale"
        | "EnvironmentSpecularScale" | "ShadowSoftness" | "Gravity" | "PlaceId" | "GameId"
        | "CreatorId" | "PlaceVersion" | "PrivateServerOwnerId" | "MaxPlayers" => return "number",
        "Text" | "Image" | "SoundId" | "ActionText" | "ObjectText" | "Texture" | "JobId"
        | "PrivateServerId" | "DisplayName" | "Message" => return "string",
        "Position" | "Size" | "Orientation" | "Velocity" | "StudsOffset" | "WorldPosition"
        | "MoveDirection" => return "Vector3",
        "CFrame" | "Focus" | "Grip" | "WorldPivot" => return "CFrame",
        "Color" | "Ambient" | "OutdoorsAmbient" | "FogColor" | "WaterColor" | "FillColor"
        | "OutlineColor" => return "Color3",
        "Parent" | "Adornee" | "PrimaryPart" | "Character" | "CameraSubject" | "OnInvoke"
        | "OnClientInvoke" | "OnServerInvoke" => return "Instance",
        _ => {}
    }
    "any"
}

fn type_ok(kind: &str, value: &Value, i: &Interp) -> bool {
    if value.is_nil() {
        return true;
    }
    match kind {
        "number" => value.number().is_some(),
        "boolean" => matches!(value, Value::Bool(_)),
        "string" => matches!(value, Value::Str(_)),
        "Vector3" => crate::roblox_data::as_vec3(value).is_some(),
        "Vector2" => crate::roblox_data::as_vec2(value).is_some(),
        "Color3" => crate::roblox_data::as_color3(value).is_some(),
        "CFrame" => crate::roblox_data::as_cframe(value).is_some(),
        "UDim2" => matches!(&value, Value::UserData(u) if matches!(u.kind, UserDataKind::UDim2(..))),
        "BrickColor" => matches!(&value, Value::UserData(u) if matches!(&u.kind, UserDataKind::Opaque { kind, .. } if kind == "BrickColor")),
        "EnumMaterial" => matches!(&value, Value::UserData(u) if matches!(&u.kind, UserDataKind::EnumItem { enum_name, .. } if enum_name == "Material")),
        "EnumFont" => matches!(&value, Value::UserData(u) if matches!(&u.kind, UserDataKind::EnumItem { enum_name, .. } if enum_name == "Font")),
        "NumberRange" => matches!(&value, Value::UserData(u) if matches!(u.kind, UserDataKind::NumberRange(..))),
        "NumberSequence" => matches!(&value, Value::UserData(u) if matches!(u.kind, UserDataKind::NumberSequence(..))),
        "ColorSequence" => matches!(&value, Value::UserData(u) if matches!(u.kind, UserDataKind::ColorSequence(..))),
        "Rect" => matches!(&value, Value::UserData(u) if matches!(u.kind, UserDataKind::Rect { .. })),
        "Font" => matches!(&value, Value::UserData(u) if matches!(u.kind, UserDataKind::Font { .. })),
        "PhysicalProperties" => matches!(&value, Value::UserData(u) if matches!(u.kind, UserDataKind::PhysicalProperties { .. })),
        "TweenInfo" => matches!(&value, Value::UserData(u) if matches!(u.kind, UserDataKind::TweenInfo { .. })),
        "Instance" => matches!(&value, Value::UserData(u) if matches!(u.kind, UserDataKind::Instance(_))),
        _ => {
            let _ = i;
            true
        }
    }
}

fn set_instance_prop(i: &mut Interp, inst: &InstanceRef, name: &str, value: Value) -> LuaResult<()> {
    if inst.borrow().destroyed {
        return Err(lua_err(format!("The Parent property of {} is locked, current parent: NULL, new parent NULL", full_name(inst))));
    }
    match name {
        "ClassName" => return Err(lua_err(format!("Unable to assign property ClassName. Property is read only"))),
        "Name" => {
            let text = expect_string(&value, "Name", 2)?;
            let text = String::from_utf8_lossy(&text).into_owned();
            inst.borrow_mut().name = text.clone();
            fire_property_changed(i, inst, "Name");
            return Ok(());
        }
        "Parent" => {
            if value.is_nil() {
                unparent(i, inst, true);
                return Ok(());
            }
            let parent = as_instance(&value).ok_or_else(|| lua_err("Parent must be an Instance or nil"))?;
            if Rc::ptr_eq(&parent, inst) {
                return Err(lua_err("Attempt to set parent of an instance to itself"));
            }
            if is_ancestor(inst, &parent) {
                return Err(lua_err("Attempt to set parent of an instance to one of its descendants"));
            }
            set_parent_with_events(i, inst, Some(parent));
            return Ok(());
        }
        _ => {}
    }
    let class = inst.borrow().class.clone();
    let kind = prop_kind(&class, name);
    if !type_ok(kind, &value, i) {
        return Err(lua_err(format!("Unable to assign property {name}. {kind} expected, got {}", value.type_name())));
    }
    if is_a(&class, "BasePart") {
        match name {
            "CFrame" => {
                if let Some((pos, rot)) = crate::roblox_data::as_cframe(&value) {
                    let orientation = euler_degrees(&rot);
                    inst.borrow_mut().props.insert("Position".into(), crate::roblox_data::mk_vec3(i, pos[0], pos[1], pos[2]));
                    inst.borrow_mut().props.insert(
                        "Orientation".into(),
                        crate::roblox_data::mk_vec3(i, orientation[0], orientation[1], orientation[2]),
                    );
                }
            }
            "Position" => {
                if let Some(p) = crate::roblox_data::as_vec3(&value) {
                    let rot = read_cframe_rot(i, inst);
                    let cf = crate::roblox_data::mk_cframe(i, [p.0, p.1, p.2], rot);
                    inst.borrow_mut().props.insert("CFrame".into(), cf);
                }
            }
            "Orientation" => {
                if let Some(o) = crate::roblox_data::as_vec3(&value) {
                    let rot = crate::roblox_data::euler_rot_deg(o.0, o.1, o.2);
                    let pos = read_position(i, inst);
                    let cf = crate::roblox_data::mk_cframe(i, [pos.0, pos.1, pos.2], rot);
                    inst.borrow_mut().props.insert("CFrame".into(), cf);
                }
            }
            _ => {}
        }
    }
    inst.borrow_mut().props.insert(name.to_string(), value);
    fire_property_changed(i, inst, name);
    Ok(())
}

fn read_position(i: &mut Interp, inst: &InstanceRef) -> (f64, f64, f64) {
    if let Some(Value::UserData(u)) = inst.borrow().props.get("Position") {
        if let UserDataKind::Vector3(x, y, z) = &u.kind {
            return (*x, *y, *z);
        }
    }
    if let Some(Value::UserData(u)) = inst.borrow().props.get("CFrame") {
        if let UserDataKind::CFrame { pos, .. } = &u.kind {
            return (pos[0], pos[1], pos[2]);
        }
    }
    let _ = i;
    (0.0, 0.0, 0.0)
}

fn read_cframe_rot(i: &mut Interp, inst: &InstanceRef) -> [[f64; 3]; 3] {
    if let Some(Value::UserData(u)) = inst.borrow().props.get("CFrame") {
        if let UserDataKind::CFrame { rot, .. } = &u.kind {
            return *rot;
        }
    }
    let _ = i;
    crate::roblox_data::identity_rot()
}

fn euler_degrees(rot: &[[f64; 3]; 3]) -> [f64; 3] {
    let (rx, ry, rz) = crate::roblox_data::euler_from_rot(rot);
    [rx.to_degrees(), ry.to_degrees(), rz.to_degrees()]
}

fn is_ancestor(candidate: &InstanceRef, of: &InstanceRef) -> bool {
    let mut cur = of.borrow().parent.as_ref().and_then(|w| w.upgrade());
    let mut guard = 0;
    while let Some(p) = cur {
        if Rc::ptr_eq(&p, candidate) {
            return true;
        }
        cur = p.borrow().parent.as_ref().and_then(|w| w.upgrade());
        guard += 1;
        if guard > 256 {
            break;
        }
    }
    false
}

fn set_parent_with_events(i: &mut Interp, child: &InstanceRef, parent: Option<InstanceRef>) {
    let old = child.borrow().parent.as_ref().and_then(|w| w.upgrade());
    Instance::set_parent(child, parent.as_ref());
    let child_value = instance_value(i, child);
    if let Some(old) = old {
        fire_signal_by_name(i, &old, "ChildRemoved", vec![child_value.clone()]);
        let mut ancestors: Vec<InstanceRef> = Vec::new();
        let mut cur = old.borrow().parent.as_ref().and_then(|w| w.upgrade());
        while let Some(p) = cur {
            ancestors.push(p.clone());
            cur = p.borrow().parent.as_ref().and_then(|w| w.upgrade());
        }
        for p in ancestors {
            fire_signal_by_name(i, &p, "DescendantRemoving", vec![child_value.clone()]);
        }
    }
    if let Some(p) = parent {
        fire_signal_by_name(i, &p, "ChildAdded", vec![child_value.clone()]);
        let parent_value = instance_value(i, &p);
        fire_signal_by_name(i, child, "AncestryChanged", vec![child_value.clone(), parent_value]);
        let mut ancestors: Vec<InstanceRef> = Vec::new();
        let mut cur = p.borrow().parent.as_ref().and_then(|w| w.upgrade());
        while let Some(ancestor) = cur {
            ancestors.push(ancestor.clone());
            cur = ancestor.borrow().parent.as_ref().and_then(|w| w.upgrade());
        }
        for ancestor in ancestors {
            fire_signal_by_name(i, &ancestor, "DescendantAdded", vec![child_value.clone()]);
        }
    }
}

fn unparent(i: &mut Interp, inst: &InstanceRef, events: bool) {
    let old = inst.borrow().parent.as_ref().and_then(|w| w.upgrade());
    if let Some(old) = old {
        Instance::set_parent(inst, None);
        if events {
            let value = instance_value(i, inst);
            fire_signal_by_name(i, &old, "ChildRemoved", vec![value.clone()]);
            fire_signal_by_name(i, inst, "AncestryChanged", vec![value.clone(), Value::Nil]);
            let mut ancestors: Vec<InstanceRef> = Vec::new();
            let mut cur = old.borrow().parent.as_ref().and_then(|w| w.upgrade());
            while let Some(p) = cur {
                ancestors.push(p.clone());
                cur = p.borrow().parent.as_ref().and_then(|w| w.upgrade());
            }
            for p in ancestors {
                fire_signal_by_name(i, &p, "DescendantRemoving", vec![value.clone()]);
            }
        }
    }
}

fn fire_property_changed(i: &mut Interp, inst: &InstanceRef, name: &str) {
    fire_signal_by_name(i, inst, "Changed", vec![Value::from_str(name)]);
    let sig = Instance::signal(inst, &format!("__prop:{name}"));
    fire_signal(i, &sig, vec![]);
}

fn fire_signal_by_name(i: &mut Interp, inst: &InstanceRef, name: &str, args: Vec<Value>) {
    let sig = Instance::signal(inst, name);
    fire_signal(i, &sig, args);
}

fn signal_value(i: &mut Interp, sig: &Rc<Signal>) -> Value {
    let key = Rc::as_ptr(sig) as *const u8 as usize;
    if let Some(v) = i.world.borrow_mut().signal_values.get(&key) {
        return v.clone();
    }
    let mt = i.world.borrow_mut().mts.get("RBXScriptSignal").cloned();
    let value = Value::UserData(Rc::new(UserData {
        kind: UserDataKind::Signal(sig.clone()),
        metatable: RefCell::new(mt),
    }));
    i.world.borrow_mut().signal_values.insert(key, value.clone());
    value
}

fn fire_signal(i: &mut Interp, sig: &Rc<Signal>, args: Vec<Value>) {
    let handlers: Vec<SignalHandler> = sig.handlers.borrow().clone();
    if handlers.is_empty() {
        return;
    }
    sig.handlers.borrow_mut().retain(|h| !h.once);
    for handler in handlers {
        match i.call_value(&handler.func, args.clone()) {
            Ok(_) => {}
            Err(Flow::Error(e)) => {
                // A budget failure here latches the stdout overflow flag;
                // `conclude` turns the whole run into a budget failure.
                let _ = i.write_stdout(format!("[event error] {}\n", e.message).as_bytes());
            }
            Err(_) => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Indexing
// ---------------------------------------------------------------------------

pub(crate) fn index_userdata(i: &mut Interp, u: &UserData, key: &Value) -> LuaResult<Option<Value>> {
    let name = match key.as_string_lossy() {
        Some(n) => n,
        None => return Ok(None),
    };
    match &u.kind {
        UserDataKind::Instance(inst) => {
            let inst = inst.clone();
            if name == "Parent" {
                return Ok(Some(parent_value(i, &inst)));
            }
            let stored = inst.borrow().props.get(&name).cloned();
            if stored.is_some() {
                return Ok(stored.map(Some).unwrap_or(None));
            }
            let class = inst.borrow().class.clone();
            if class == "DataModel" {
                let svc = i.world.borrow_mut().services.get(&name).cloned();
                if let Some(svc) = svc {
                    return Ok(Some(instance_value(i, &svc)));
                }
            }
            if is_instance_method(&name) {
                return Ok(Some(bound(&name)));
            }
            if is_instance_signal(&class, &name) {
                let sig = Instance::signal(&inst, &name);
                return Ok(Some(signal_value(i, &sig)));
            }
            if let Some(v) = read_prop(i, &inst, &name) {
                return Ok(Some(v));
            }
            i.note_simulated(&format!("{class}.{name}"));
            Ok(Some(Value::Nil))
        }
        UserDataKind::Signal(_sig) => {
            if matches!(name.as_str(), "Connect" | "Once" | "ConnectParallel" | "Wait") {
                return Ok(Some(bound(&name)));
            }
            Ok(None)
        }
        UserDataKind::Connection { .. } => {
            if matches!(name.as_str(), "Disconnect" | "Connected") {
                if name == "Connected" {
                    let connected = match &u.kind {
                        UserDataKind::Connection { signal, id } => signal.handlers.borrow().iter().any(|h| h.id == *id),
                        _ => false,
                    };
                    return Ok(Some(Value::Bool(connected)));
                }
                return Ok(Some(bound(&name)));
            }
            Ok(None)
        }
        UserDataKind::EnumCategory(cat) => {
            if name == "GetEnumItems" || name == "GetName" {
                return Ok(Some(bound(&name)));
            }
            if name == "Name" {
                return Ok(Some(Value::from_str(cat)));
            }
            Ok(Some(enum_item(i, cat, &name)))
        }
        UserDataKind::EnumItem { enum_name, item, value } => match name.as_str() {
            "Name" => Ok(Some(Value::from_str(item))),
            "Value" => Ok(Some(Value::Int(*value))),
            "EnumType" => Ok(Some(enum_category(i, enum_name))),
            _ => Ok(None),
        },
        UserDataKind::Opaque { kind, fields } => {
            if kind == "Enum" {
                return Ok(Some(enum_category(i, &name)));
            }
            if matches!(kind.as_str(), "Tween" | "DataStore" | "Path" | "AnimationTrack") {
                let is_method = match kind.as_str() {
                    "Tween" => matches!(name.as_str(), "Play" | "Cancel" | "Pause"),
                    "DataStore" => matches!(
                        name.as_str(),
                        "GetAsync" | "SetAsync" | "UpdateAsync" | "RemoveAsync" | "IncrementAsync"
                            | "GetSortedAsync" | "GetVersionAsync" | "RemoveVersionAsync"
                    ),
                    "Path" => matches!(name.as_str(), "ComputeAsync" | "GetWaypoints" | "Destroy"),
                    "AnimationTrack" => matches!(name.as_str(), "Play" | "Stop" | "AdjustSpeed" | "GetTimeOfKeyframe"),
                    _ => false,
                };
                if is_method {
                    return Ok(Some(bound(&name)));
                }
                if let Some(v) = fields.borrow().get(&name) {
                    return Ok(Some(v.clone()));
                }
                return Ok(None);
            }
            if let Some(v) = fields.borrow().get(&name) {
                return Ok(Some(v.clone()));
            }
            Ok(None)
        }
        _ => match crate::roblox_data::index_userdata(i, u, &name) {
            Some(v) => Ok(Some(v)),
            None => Ok(None),
        },
    }
}

pub(crate) fn set_userdata(i: &mut Interp, u: &UserData, key: &Value, value: &Value) -> LuaResult<bool> {
    let name = match key.as_string_lossy() {
        Some(n) => n,
        None => return Ok(false),
    };
    if let UserDataKind::Instance(inst) = &u.kind {
        let inst = inst.clone();
        set_instance_prop(i, &inst, &name, value.clone())?;
        return Ok(true);
    }
    Ok(false)
}

fn bound(name: &str) -> Value {
    builtin(name, vec![Value::from_str(name)], method)
}

fn is_instance_method(name: &str) -> bool {
    matches!(
        name,
        "GetChildren" | "GetDescendants" | "FindFirstChild" | "FindFirstChildOfClass"
            | "FindFirstChildWhichIsA" | "WaitForChild" | "IsA" | "Destroy" | "ClearAllChildren"
            | "Clone" | "GetAttribute" | "SetAttribute" | "GetAttributes"
            | "GetAttributeChangedSignal" | "GetPropertyChangedSignal" | "FindFirstAncestor"
            | "FindFirstAncestorOfClass" | "FindFirstAncestorWhichIsA" | "GetFullName"
            | "IsDescendantOf" | "GetService" | "FindService" | "GetPlayers" | "GetAllPlayers"
            | "GetPlayerFromCharacter" | "GetRankInGroup" | "GetRoleInGroup" | "IsInGroup"
            | "Kick" | "GetMouse" | "GetNetworkPing" | "LoadCharacter" | "FireServer"
            | "FireClient" | "FireAllClients" | "InvokeServer" | "InvokeClient" | "Fire"
            | "Invoke" | "JSONEncode" | "JSONDecode" | "GenerateGUID" | "UrlEncode"
            | "GetAsync" | "PostAsync" | "RequestAsync" | "GetTags" | "GetTagged" | "AddTag"
            | "RemoveTag" | "HasTag" | "GetInstanceAddedSignal" | "GetInstanceRemovedSignal"
            | "AddItem" | "Create" | "GetValue" | "Play" | "Stop" | "Pause" | "Resume"
            | "TweenPosition" | "TweenSize" | "TweenSizeAndPosition" | "Raycast"
            | "FindPartOnRay" | "FindPartOnRayWithIgnoreList" | "FindPartOnRayWithWhitelist"
            | "GetPartBoundsInBox" | "GetPartBoundsInRadius" | "GetPartsInPart"
            | "WorldToScreenPoint" | "WorldToViewportPoint" | "ScreenPointToRay"
            | "ViewportPointToRay" | "GetMass" | "GetConnectedParts" | "GetTouchingParts"
            | "GetJoints" | "SetNetworkOwner" | "GetNetworkOwner" | "SetNetworkOwnershipAuto"
            | "GetRootPart" | "GetPivot" | "PivotTo" | "GetPrimaryPartCFrame"
            | "SetPrimaryPartCFrame" | "GetBoundingBox" | "MoveTo" | "ScaleTo" | "GetScale"
            | "BreakJoints" | "MakeJoints" | "TakeDamage" | "Move" | "ChangeState"
            | "EquipTool" | "UnequipTools" | "GetState" | "LoadAnimation"
            | "GetPlayingAnimationTracks" | "IsKeyDown" | "GetKeysPressed" | "GetMouseLocation"
            | "GetFocusedTextBox" | "GetLastInputType" | "BindToRenderStep"
            | "UnbindFromRenderStep" | "ReadVoxels" | "WriteVoxels" | "GetDataStore"
            | "GetOrderedDataStore" | "GetGlobalDataStore" | "PreloadAsync" | "GetCurrentPage"
            | "AdvanceToNextPage" | "GetActor" | "GetDebugId"
    )
}

fn is_instance_signal(class: &str, name: &str) -> bool {
    if matches!(
        name,
        "Changed" | "ChildAdded" | "ChildRemoved" | "DescendantAdded" | "DescendantRemoving"
            | "AncestryChanged" | "Destroying" | "AttributeChanged"
    ) {
        return true;
    }
    if matches!(name, "Touched" | "TouchEnded") {
        return is_a(class, "BasePart");
    }
    if matches!(
        name,
        "Died" | "HealthChanged" | "StateChanged" | "Running" | "Jumping" | "Climbing"
            | "Falling" | "Seated" | "GettingUp"
    ) {
        return is_a(class, "Humanoid");
    }
    match name {
        "CharacterAdded" | "CharacterRemoving" | "Chatted" | "Idled" | "GameplayPaused" => {
            is_a(class, "Player") || class == "Players"
        }
        "PlayerAdded" | "PlayerRemoving" | "PlayerCharacterAdded" => class == "Players",
        "OnClientEvent" | "OnServerEvent" => class == "RemoteEvent",
        "OnClientInvoke" | "OnServerInvoke" => class == "RemoteFunction",
        "Event" => class == "BindableEvent",
        "MouseClick" | "MouseHoverEnter" | "MouseHoverLeave" | "RightMouseClick" => {
            class == "ClickDetector"
        }
        "Deactivated" | "Equipped" | "Unequipped" => is_a(class, "Tool"),
        "Ended" | "Played" | "Stopped" | "Paused" | "Resumed" | "DidLoop" => class == "Sound",
        "Heartbeat" | "Stepped" | "RenderStepped" | "PreRender" | "PostRender"
        | "PreSimulation" | "PostSimulation" | "PreAnimation" => class == "RunService",
        "MouseButton1Click" | "MouseButton1Down" | "MouseButton1Up" | "MouseButton2Click"
        | "MouseButton2Down" | "MouseButton2Up" | "MouseEnter" | "MouseLeave" | "MouseMoved" => {
            is_a(class, "GuiButton")
        }
        "InputBegan" | "InputChanged" | "InputEnded" => {
            is_a(class, "GuiButton") || class == "UserInputService"
        }
        "TouchStarted" | "TouchMoved" | "TouchEnded" => class == "UserInputService",
        "FocusLost" | "Focused" | "ReturnPressed" => class == "TextBox",
        "Triggered" => class == "ProximityPrompt",
        "TagAdded" | "TagRemoved" => class == "CollectionService",
        "Completed" => class == "TweenService" || class == "Tween",
        "Activated" | "PromptButtonHoldBegan" | "PromptButtonHoldEnded" => {
            class == "ProximityPrompt" || is_a(class, "Tool")
        }
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Cross-cutting helpers used by the methods above
// ---------------------------------------------------------------------------

fn ensure_camera(i: &mut Interp) -> InstanceRef {
    if let Some(cam) = i.world.borrow_mut().camera.clone() {
        return cam;
    }
    let cam = i.world.borrow_mut().new_instance("Camera", "Camera");
    if let Some(ws) = i.world.borrow_mut().workspace.clone() {
        Instance::set_parent(&cam, Some(&ws));
    }
    i.world.borrow_mut().camera = Some(cam.clone());
    cam
}

fn camera_state(cam: &InstanceRef) -> ([f64; 3], [[f64; 3]; 3], f64) {
    let mut pos = [0.0f64; 3];
    let mut rot = crate::roblox_data::identity_rot();
    let mut fov = 70.0f64;
    {
        let b = cam.borrow();
        if let Some(Value::UserData(u)) = b.props.get("CFrame") {
            if let UserDataKind::CFrame { pos: p, rot: r } = &u.kind {
                pos = *p;
                rot = *r;
            }
        }
        if let Some(v) = b.props.get("FieldOfView").and_then(|v| v.as_f64()) {
            fov = v;
        }
    }
    (pos, rot, fov)
}

fn rotate_vec(rot: &[[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    [
        rot[0][0] * v[0] + rot[0][1] * v[1] + rot[0][2] * v[2],
        rot[1][0] * v[0] + rot[1][1] * v[1] + rot[1][2] * v[2],
        rot[2][0] * v[0] + rot[2][1] * v[1] + rot[2][2] * v[2],
    ]
}

fn camera_project(i: &mut Interp, cam: &InstanceRef, p: (f64, f64, f64)) -> (Value, bool) {
    let (pos, rot, fov) = camera_state(cam);
    let rel = [p.0 - pos[0], p.1 - pos[1], p.2 - pos[2]];
    let right = [rot[0][0], rot[1][0], rot[2][0]];
    let up = [rot[0][1], rot[1][1], rot[2][1]];
    let back = [rot[0][2], rot[1][2], rot[2][2]];
    let depth = -(rel[0] * back[0] + rel[1] * back[1] + rel[2] * back[2]);
    let (w, h) = (1920.0f64, 1080.0f64);
    let tan = (fov.to_radians() * 0.5).tan().max(1e-6);
    let x = rel[0] * right[0] + rel[1] * right[1] + rel[2] * right[2];
    let y = rel[0] * up[0] + rel[1] * up[1] + rel[2] * up[2];
    if depth <= 1e-6 {
        return (crate::roblox_data::mk_vec3(i, 0.0, 0.0, 0.0), false);
    }
    let sx = (x / depth) * (w * 0.5) / tan + w * 0.5;
    let sy = -(y / depth) * (h * 0.5) / tan + h * 0.5;
    let on = sx >= 0.0 && sx <= w && sy >= 0.0 && sy <= h;
    (crate::roblox_data::mk_vec3(i, sx, sy, depth), on)
}

fn camera_ray(i: &mut Interp, cam: &InstanceRef, x: f64, y: f64) -> Value {
    let (pos, rot, fov) = camera_state(cam);
    let (w, h) = (1920.0f64, 1080.0f64);
    let tan = (fov.to_radians() * 0.5).tan().max(1e-6);
    let vx = (x - w * 0.5) * 2.0 / w * tan;
    let vy = -(y - h * 0.5) * 2.0 / h * tan;
    let dir = rotate_vec(&rot, [vx, vy, -1.0]);
    let len = (dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2]).sqrt().max(1e-9);
    let dir = [dir[0] / len, dir[1] / len, dir[2] / len];
    let mut fields = BTreeMap::new();
    fields.insert("Origin".to_string(), crate::roblox_data::mk_vec3(i, pos[0], pos[1], pos[2]));
    fields.insert("Direction".to_string(), crate::roblox_data::mk_vec3(i, dir[0], dir[1], dir[2]));
    fields.insert("Unit".to_string(), crate::roblox_data::mk_vec3(i, dir[0], dir[1], dir[2]));
    opaque_value(i, "Ray", fields)
}

fn model_pivot(i: &mut Interp, inst: &InstanceRef) -> Value {
    if let Some(v) = inst.borrow().props.get("WorldPivot").cloned() {
        return v;
    }
    let primary = inst.borrow().props.get("PrimaryPart").cloned().and_then(|v| as_instance(&v));
    if let Some(p) = primary {
        let cf = read_prop(i, &p, "CFrame").unwrap_or(Value::Nil);
        if !cf.is_nil() {
            return cf;
        }
    }
    crate::roblox_data::mk_cframe(i, [0.0; 3], crate::roblox_data::identity_rot())
}

fn destroy_tree(i: &mut Interp, inst: &InstanceRef) {
    if inst.borrow().destroyed {
        return;
    }
    fire_signal_by_name(i, inst, "Destroying", vec![]);
    inst.borrow_mut().destroyed = true;
    let kids = inst.borrow().children.clone();
    for kid in kids {
        destroy_tree(i, &kid);
    }
    unparent(i, inst, true);
}

fn clone_tree(i: &mut Interp, inst: &InstanceRef) -> InstanceRef {
    let (class, name, props, attrs) = {
        let b = inst.borrow();
        (b.class.clone(), b.name.clone(), b.props.clone(), b.attributes.clone())
    };
    let copy = i.world.borrow_mut().new_instance(&class, &name);
    {
        let mut c = copy.borrow_mut();
        c.props = props;
        c.attributes = attrs;
    }
    let kids = inst.borrow().children.clone();
    for kid in kids {
        let kc = clone_tree(i, &kid);
        Instance::set_parent(&kc, Some(&copy));
    }
    copy
}

fn get_or_create_service(i: &mut Interp, name: &str) -> LuaResult<InstanceRef> {
    if let Some(svc) = i.world.borrow_mut().services.get(name).cloned() {
        return Ok(svc);
    }
    if !SERVICE_NAMES.contains(&name) {
        i.note_simulated(&format!("Game:GetService({name}) service is not modeled"));
    }
    let svc = i.world.borrow_mut().new_instance(name, name);
    if let Some(game) = i.world.borrow_mut().game.clone() {
        Instance::set_parent(&svc, Some(&game));
    }
    i.world.borrow_mut().services.insert(name.to_string(), svc.clone());
    Ok(svc)
}

fn instance_tags(inst: &InstanceRef) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for key in inst.borrow().props.keys() {
        if let Some(rest) = key.strip_prefix('\u{1}') {
            if let Some(tag) = rest.strip_prefix("tag:") {
                out.push(tag.to_string());
            }
        }
    }
    out
}

fn get_data_store(i: &mut Interp, key: &str) -> Value {
    if let Some(v) = i.world.borrow_mut().data_stores.get(key).cloned() {
        return v;
    }
    let mut fields = BTreeMap::new();
    fields.insert("Data".to_string(), Value::table());
    fields.insert("Key".to_string(), Value::from_str(key));
    let v = opaque_value(i, "DataStore", fields);
    i.world.borrow_mut().data_stores.insert(key.to_string(), v.clone());
    v
}

fn thread_value(i: &mut Interp, func: Value) -> Value {
    let id = i.thread_seq.get();
    i.thread_seq.set(id + 1);
    Value::Thread(Rc::new(RefCell::new(Thread::new(id, func))))
}

// ---------------------------------------------------------------------------
// Enums
// ---------------------------------------------------------------------------

const ENUM_MATERIAL: &[(&str, i64)] = &[
    ("Plastic", 256), ("SmoothPlastic", 272), ("Neon", 288), ("Wood", 512),
    ("WoodPlanks", 528), ("Marble", 784), ("Slate", 800), ("Concrete", 816),
    ("Granite", 832), ("Brick", 848), ("Pebble", 864), ("Cobblestone", 880),
    ("Rock", 896), ("Sandstone", 912), ("Basalt", 928), ("CrackedLava", 944),
    ("Limestone", 960), ("Pavement", 976), ("CorrodedMetal", 1040),
    ("DiamondPlate", 1056), ("Foil", 1072), ("Metal", 1088), ("Grass", 1280),
    ("LeafyGrass", 1284), ("Sand", 1296), ("Fabric", 1312), ("Snow", 1328),
    ("Mud", 1344), ("Ground", 1360), ("Asphalt", 1376), ("Ice", 1536),
    ("Glass", 1568), ("ForceField", 1584), ("Water", 2048), ("Cardboard", 2304),
    ("Carpet", 2336), ("CeramicTiles", 2368), ("ClayRoofTiles", 2384),
    ("RoofShingles", 2400), ("Leather", 2416), ("Plaster", 2432), ("Rubber", 2448),
];

const ENUM_FONT: &[(&str, i64)] = &[
    ("Legacy", 0), ("Arial", 1), ("ArialBold", 2), ("SourceSans", 3),
    ("SourceSansBold", 4), ("SourceSansLight", 5), ("SourceSansItalic", 6),
    ("Bodoni", 7), ("Garamond", 8), ("Cartoon", 9), ("Code", 10),
    ("Highway", 11), ("SciFi", 12), ("Arcade", 13), ("Fantasy", 14),
    ("Antique", 15), ("Gotham", 16), ("GothamMedium", 17), ("GothamBold", 18),
    ("GothamBlack", 19), ("AmaticSC", 20), ("Bangers", 21), ("Creepster", 22),
    ("DenkOne", 23), ("Fondamento", 24), ("FredokaOne", 25), ("GrenzeGotisch", 26),
    ("IndieFlower", 27), ("JosefinSans", 28), ("Jura", 29), ("Kalam", 30),
    ("LuckiestGuy", 31), ("Merriweather", 32), ("Michroma", 33), ("Nunito", 34),
    ("Oswald", 35), ("PatrickHand", 36), ("PermanentMarker", 37), ("Roboto", 38),
    ("RobotoCondensed", 39), ("RobotoMono", 40), ("Sarpanch", 41), ("SpecialElite", 42),
    ("TitilliumWeb", 43), ("Ubuntu", 44),
];

const ENUM_FONT_WEIGHT: &[(&str, i64)] = &[
    ("Thin", 100), ("ExtraLight", 200), ("Light", 300), ("Regular", 400),
    ("Medium", 500), ("SemiBold", 600), ("Bold", 700), ("ExtraBold", 800),
    ("Heavy", 900),
];

const ENUM_FONT_STYLE: &[(&str, i64)] = &[("Normal", 0), ("Italic", 1)];

const ENUM_PLAYBACK_STATE: &[(&str, i64)] = &[
    ("Begin", 0), ("Delayed", 1), ("Playing", 2), ("Paused", 3),
    ("Completed", 4), ("Cancelled", 5),
];

const ENUM_HUMANOID_STATE: &[(&str, i64)] = &[
    ("FallingDown", 0), ("Running", 1), ("RunningNoPhysics", 2), ("Climbing", 3),
    ("StrafingNoPhysics", 4), ("Ragdoll", 5), ("GettingUp", 6), ("Jumping", 7),
    ("Landed", 8), ("Flying", 9), ("Freefall", 10), ("Seated", 11),
    ("PlatformStanding", 12), ("Dead", 13), ("Swimming", 14), ("Physics", 15),
    ("None", 16),
];

const ENUM_EASING_STYLE: &[(&str, i64)] = &[
    ("Linear", 0), ("Sine", 1), ("Back", 2), ("Quad", 3), ("Quart", 4),
    ("Quint", 5), ("Bounce", 6), ("Elastic", 7), ("Exponential", 8),
    ("Circular", 9), ("Cubic", 10),
];

const ENUM_EASING_DIRECTION: &[(&str, i64)] = &[("In", 0), ("Out", 1), ("InOut", 2)];

const ENUM_USER_INPUT: &[(&str, i64)] = &[
    ("MouseButton1", 0), ("MouseButton2", 1), ("MouseButton3", 2), ("MouseWheel", 3),
    ("MouseMovement", 4), ("Touch", 7), ("Keyboard", 8), ("Focus", 9),
    ("Accelerometer", 10), ("Gyro", 11), ("TextInput", 12), ("InputMethod", 13),
    ("None", 14), ("Gamepad1", 100), ("Gamepad2", 101), ("Gamepad3", 102),
    ("Gamepad4", 103), ("Gamepad5", 104), ("Gamepad6", 105), ("Gamepad7", 106),
    ("Gamepad8", 107),
];

const ENUM_CAMERA_TYPE: &[(&str, i64)] = &[
    ("Fixed", 0), ("Attach", 1), ("Watch", 2), ("Track", 3), ("Follow", 4),
    ("Custom", 5), ("Scriptable", 6), ("Orbital", 7),
];

const ENUM_NORMAL_ID: &[(&str, i64)] = &[
    ("Right", 0), ("Top", 1), ("Back", 2), ("Left", 3), ("Bottom", 4), ("Front", 5),
];

const ENUM_AXIS: &[(&str, i64)] = &[("X", 0), ("Y", 1), ("Z", 2)];

const ENUM_ZINDEX: &[(&str, i64)] = &[("Global", 0), ("Sibling", 1)];

const ENUM_SURFACE: &[(&str, i64)] = &[
    ("Smooth", 0), ("Glue", 1), ("Weld", 2), ("Studs", 3), ("Inlet", 4),
    ("Universal", 5), ("SmoothNoOutlines", 6),
];

const ENUM_ROLLOFF: &[(&str, i64)] = &[
    ("Inverse", 0), ("Linear", 1), ("LinearSquare", 2), ("InverseTapered", 3),
];

const ENUM_TEXT_X: &[(&str, i64)] = &[("Left", 0), ("Center", 1), ("Right", 2)];
const ENUM_TEXT_Y: &[(&str, i64)] = &[("Top", 0), ("Center", 1), ("Bottom", 2)];

const ENUM_HORIZONTAL: &[(&str, i64)] = &[("Left", 0), ("Center", 1), ("Right", 2)];
const ENUM_VERTICAL: &[(&str, i64)] = &[("Top", 0), ("Center", 1), ("Bottom", 2)];

const ENUM_FILL_DIRECTION: &[(&str, i64)] = &[("Horizontal", 0), ("Vertical", 1)];
const ENUM_SORT_ORDER: &[(&str, i64)] = &[("LayoutOrder", 0), ("Name", 1), ("Custom", 2)];
const ENUM_SCROLL_DIRECTION: &[(&str, i64)] = &[("X", 0), ("Y", 1), ("XY", 2)];
const ENUM_TEXT_TRUNCATE: &[(&str, i64)] = &[("None", 0), ("AtEnd", 1)];
const ENUM_SCALE_TYPE: &[(&str, i64)] = &[
    ("Stretch", 0), ("Slice", 1), ("Tile", 2), ("Fit", 3), ("Crop", 4),
];
const ENUM_AUTOMATIC_SIZE: &[(&str, i64)] = &[("None", 0), ("X", 1), ("Y", 2), ("XY", 3)];
const ENUM_SIZE_CONSTRAINT: &[(&str, i64)] = &[
    ("RelativeXY", 0), ("RelativeXX", 1), ("RelativeYY", 2),
];

const ENUM_MEMBERSHIP: &[(&str, i64)] = &[
    ("None", 0), ("BuildersClub", 1), ("TurboBuildersClub", 2),
    ("OutrageousBuildersClub", 3), ("Premium", 4),
];

const ENUM_PLATFORM: &[(&str, i64)] = &[
    ("Windows", 0), ("OSX", 1), ("IOS", 2), ("Android", 3), ("XboxOne", 4),
    ("PS4", 5), ("PS3", 6), ("XBox360", 7), ("WiiU", 8), ("NX", 9),
    ("Ouya", 10), ("AndroidTV", 11), ("Chromebook", 12), ("Linux", 13),
    ("SteamOS", 14), ("WebOS", 15), ("DOS", 16), ("BeOS", 17), ("UWP", 18),
    ("None", 19),
];

const ENUM_RENDER_PRIORITY: &[(&str, i64)] = &[
    ("First", 0), ("Input", 100), ("Camera", 200), ("Character", 300), ("Last", 2000),
];

const ENUM_HIGHLIGHT_DEPTH: &[(&str, i64)] = &[
    ("AlwaysOnTop", 0), ("Occluded", 1), ("AlwaysOnTopAndOccluded", 2),
];

const ENUM_PROMPT_STYLE: &[(&str, i64)] = &[("Default", 0), ("Custom", 1)];
const ENUM_PROMPT_STATE: &[(&str, i64)] = &[("Hidden", 0), ("Visible", 1)];

const ENUM_PART_TYPE: &[(&str, i64)] = &[
    ("Ball", 0), ("Block", 1), ("Cylinder", 2), ("Wedge", 3), ("CornerWedge", 4),
];

const ENUM_TEAM_COLOR: &[(&str, i64)] = &[
    ("White", 1), ("Black", 1003), ("Red", 1004), ("Blue", 23), ("Green", 37),
    ("Yellow", 24), ("Gray", 194),
];

const ENUM_ANIMATION_PRIORITY: &[(&str, i64)] = &[
    ("Core", 0), ("Idle", 1), ("Movement", 2), ("Action", 3),
];

const ENUM_KEYCODE: &[(&str, i64)] = &[
    ("Unknown", 0), ("Backspace", 8), ("Tab", 9), ("Return", 13), ("Escape", 27),
    ("Space", 32), ("Quote", 39), ("Comma", 44), ("Minus", 45), ("Period", 46),
    ("Slash", 47), ("Zero", 48), ("One", 49), ("Two", 50), ("Three", 51),
    ("Four", 52), ("Five", 53), ("Six", 54), ("Seven", 55), ("Eight", 56),
    ("Nine", 57), ("Semicolon", 59), ("Equals", 61), ("LeftBracket", 91),
    ("BackSlash", 92), ("RightBracket", 93), ("Backquote", 96), ("A", 97),
    ("B", 98), ("C", 99), ("D", 100), ("E", 101), ("F", 102), ("G", 103),
    ("H", 104), ("I", 105), ("J", 106), ("K", 107), ("L", 108), ("M", 109),
    ("N", 110), ("O", 111), ("P", 112), ("Q", 113), ("R", 114), ("S", 115),
    ("T", 116), ("U", 117), ("V", 118), ("W", 119), ("X", 120), ("Y", 121),
    ("Z", 122), ("LeftAlt", 308), ("RightAlt", 307), ("LeftControl", 306),
    ("RightControl", 305), ("LeftShift", 304), ("RightShift", 303),
    ("Up", 273), ("Down", 274), ("Right", 275), ("Left", 276),
    ("F1", 282), ("F2", 283), ("F3", 284), ("F4", 285), ("F5", 286),
    ("F6", 287), ("F7", 288), ("F8", 289), ("F9", 290), ("F10", 291),
    ("F11", 292), ("F12", 293), ("MouseButton1", 1001), ("MouseButton2", 1002),
    ("ButtonX", 1005), ("ButtonY", 1006), ("ButtonA", 1007), ("ButtonB", 1008),
];

fn enum_items(cat: &str) -> Option<&'static [(&'static str, i64)]> {
    Some(match cat {
        "Material" => ENUM_MATERIAL,
        "Font" => ENUM_FONT,
        "FontWeight" => ENUM_FONT_WEIGHT,
        "FontStyle" => ENUM_FONT_STYLE,
        "PlaybackState" => ENUM_PLAYBACK_STATE,
        "HumanoidStateType" => ENUM_HUMANOID_STATE,
        "EasingStyle" => ENUM_EASING_STYLE,
        "EasingDirection" => ENUM_EASING_DIRECTION,
        "UserInputType" => ENUM_USER_INPUT,
        "CameraType" => ENUM_CAMERA_TYPE,
        "NormalId" => ENUM_NORMAL_ID,
        "Axis" => ENUM_AXIS,
        "ZIndexBehavior" => ENUM_ZINDEX,
        "SurfaceType" => ENUM_SURFACE,
        "RollOffMode" => ENUM_ROLLOFF,
        "TextXAlignment" => ENUM_TEXT_X,
        "TextYAlignment" => ENUM_TEXT_Y,
        "HorizontalAlignment" => ENUM_HORIZONTAL,
        "VerticalAlignment" => ENUM_VERTICAL,
        "FillDirection" => ENUM_FILL_DIRECTION,
        "SortOrder" => ENUM_SORT_ORDER,
        "ScrollingDirection" => ENUM_SCROLL_DIRECTION,
        "TextTruncate" => ENUM_TEXT_TRUNCATE,
        "ScaleType" => ENUM_SCALE_TYPE,
        "AutomaticSize" => ENUM_AUTOMATIC_SIZE,
        "SizeConstraint" => ENUM_SIZE_CONSTRAINT,
        "MembershipType" => ENUM_MEMBERSHIP,
        "Platform" => ENUM_PLATFORM,
        "RenderPriority" => ENUM_RENDER_PRIORITY,
        "HighlightDepthMode" => ENUM_HIGHLIGHT_DEPTH,
        "ProximityPromptStyle" => ENUM_PROMPT_STYLE,
        "ProximityPromptState" => ENUM_PROMPT_STATE,
        "PartType" => ENUM_PART_TYPE,
        "TeamColor" => ENUM_TEAM_COLOR,
        "AnimationPriority" => ENUM_ANIMATION_PRIORITY,
        "KeyCode" => ENUM_KEYCODE,
        "BorderMode" => {
            return Some(&[("Outline", 0), ("Middle", 1)]);
        }
        "CreatorType" => {
            return Some(&[("User", 0), ("Group", 1)]);
        }
        "Technology" => {
            return Some(&[
                ("Legacy", 0), ("Voxel", 1), ("Compatibility", 2), ("ShadowMap", 3),
                ("Future", 4),
            ]);
        }
        "ChatColor" => {
            return Some(&[("Blue", 0), ("Green", 1), ("Red", 2), ("White", 3)]);
        }
        _ => return None,
    })
}

fn stable_hash_pair(a: &str, b: &str) -> i64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for byte in a.bytes().chain(b"::".iter().copied()).chain(b.bytes()) {
        h ^= byte as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    (h & 0x7fff_ffff) as i64
}

fn enum_category(i: &mut Interp, cat: &str) -> Value {
    let key = format!("cat:{cat}");
    if let Some(v) = i.world.borrow_mut().enum_values.get(&key).cloned() {
        return v;
    }
    let value = Value::UserData(Rc::new(UserData {
        kind: UserDataKind::EnumCategory(cat.to_string()),
        metatable: RefCell::new(i.world.borrow_mut().mts.get("Enum").cloned()),
    }));
    i.world.borrow_mut().enum_values.insert(key, value.clone());
    value
}

fn enum_item(i: &mut Interp, cat: &str, item: &str) -> Value {
    let key = format!("item:{cat}:{item}");
    if let Some(v) = i.world.borrow_mut().enum_values.get(&key).cloned() {
        return v;
    }
    let found = enum_items(cat).and_then(|items| {
        items.iter().find(|(name, _)| *name == item).map(|(_, value)| *value)
    });
    let value = match found {
        Some(v) => v,
        None => {
            i.note_simulated(&format!("unknown enum item Enum.{cat}.{item}"));
            stable_hash_pair(cat, item)
        }
    };
    let u = Value::UserData(Rc::new(UserData {
        kind: UserDataKind::EnumItem {
            enum_name: cat.to_string(),
            item: item.to_string(),
            value,
        },
        metatable: RefCell::new(i.world.borrow_mut().mts.get("EnumItem").cloned()),
    }));
    i.world.borrow_mut().enum_values.insert(key, u.clone());
    u
}

pub(crate) fn enum_from_int(i: &mut Interp, cat: &str, value: i64) -> Value {
    let item = enum_items(cat)
        .and_then(|items| items.iter().find(|(_, v)| *v == value).map(|(name, _)| *name));
    match item {
        Some(name) => enum_item(i, cat, name),
        None => Value::Nil,
    }
}

fn enum_root(i: &mut Interp) -> Value {
    if let Some(v) = i.world.borrow_mut().enum_values.get("root").cloned() {
        return v;
    }
    let value = Value::UserData(Rc::new(UserData {
        kind: UserDataKind::Opaque { kind: "Enum".to_string(), fields: RefCell::new(BTreeMap::new()) },
        metatable: RefCell::new(None),
    }));
    i.world.borrow_mut().enum_values.insert("root".to_string(), value.clone());
    value
}

// ---------------------------------------------------------------------------
// Default properties
// ---------------------------------------------------------------------------

fn default_prop(i: &mut Interp, class: &str, name: &str) -> Option<Value> {
    if name == "Archivable" {
        return Some(Value::Bool(true));
    }
    if is_a(class, "BasePart") {
        match name {
            "Size" => return Some(crate::roblox_data::mk_vec3(i, 4.0, 1.0, 2.0)),
            "Position" => return Some(crate::roblox_data::mk_vec3(i, 0.0, 0.0, 0.0)),
            "Orientation" => return Some(crate::roblox_data::mk_vec3(i, 0.0, 0.0, 0.0)),
            "CFrame" => {
                return Some(crate::roblox_data::mk_cframe(
                    i,
                    [0.0; 3],
                    crate::roblox_data::identity_rot(),
                ))
            }
            "Velocity" | "AssemblyLinearVelocity" | "AssemblyAngularVelocity" | "RotVelocity" => {
                return Some(crate::roblox_data::mk_vec3(i, 0.0, 0.0, 0.0))
            }
            "MoveDirection" => return Some(crate::roblox_data::mk_vec3(i, 0.0, 0.0, 0.0)),
            "Anchored" | "CanCollide" | "CanTouch" | "CanQuery" | "CastShadow" | "Locked"
            | "Massless" => return Some(Value::Bool(false)),
            "Transparency" | "Reflectance" => return Some(Value::Num(0.0)),
            "Material" => return Some(enum_item(i, "Material", "Plastic")),
            "BrickColor" => return Some(crate::roblox_data::brickcolor_by_name(i, "Medium stone grey")),
            "Color" => {
                return Some(crate::roblox_data::mk_color3(
                    i,
                    163.0 / 255.0,
                    162.0 / 255.0,
                    165.0 / 255.0,
                ))
            }
            _ => {}
        }
        if name == "CustomPhysicalProperties" {
            return Some(Value::Nil);
        }
    }
    if is_a(class, "ValueBase") && name == "Value" {
        return Some(match class {
            "IntValue" => Value::Int(0),
            "NumberValue" => Value::Num(0.0),
            "StringValue" => Value::string(String::new()),
            "BoolValue" => Value::Bool(false),
            "CFrameValue" => crate::roblox_data::mk_cframe(
                i,
                [0.0; 3],
                crate::roblox_data::identity_rot(),
            ),
            "Vector3Value" => crate::roblox_data::mk_vec3(i, 0.0, 0.0, 0.0),
            "Color3Value" => crate::roblox_data::mk_color3(i, 0.0, 0.0, 0.0),
            "BrickColorValue" => crate::roblox_data::brickcolor_by_name(i, "Medium stone grey"),
            _ => return None,
        });
    }
    if is_a(class, "GuiObject") {
        match name {
            "Size" | "Position" => return Some(crate::roblox_data::mk_udim2(i, 0.0, 0.0, 0.0, 0.0)),
            "AnchorPoint" => return Some(crate::roblox_data::mk_vec2(i, 0.0, 0.0)),
            "BackgroundColor3" => {
                return Some(crate::roblox_data::mk_color3(
                    i,
                    163.0 / 255.0,
                    162.0 / 255.0,
                    165.0 / 255.0,
                ))
            }
            "BackgroundTransparency" | "TextTransparency" | "ImageTransparency"
            | "TextStrokeTransparency" => return Some(Value::Num(if name == "TextStrokeTransparency" { 1.0 } else { 0.0 })),
            "BorderSizePixel" => return Some(Value::Int(1)),
            "Rotation" => return Some(Value::Num(0.0)),
            "ZIndex" => return Some(Value::Int(1)),
            "LayoutOrder" => return Some(Value::Int(0)),
            "Visible" | "ClipsDescendants" | "TextScaled" | "TextWrapped" => {
                return Some(Value::Bool(false))
            }
            "Text" | "Image" | "PlaceholderText" => return Some(Value::string(String::new())),
            "TextSize" => return Some(Value::Num(14.0)),
            "TextColor3" | "TextStrokeColor3" => {
                return Some(crate::roblox_data::mk_color3(i, 0.0, 0.0, 0.0))
            }
            "ImageColor3" => return Some(crate::roblox_data::mk_color3(i, 1.0, 1.0, 1.0)),
            "Font" => return Some(enum_item(i, "Font", "Legacy")),
            "FontFace" => {
                return Some(crate::roblox_data::mk_font(i, "Legacy".to_string(), 400, 0))
            }
            "SliceCenter" => {
                return Some(crate::roblox_data::mk_rect(i, (0.0, 0.0), (0.0, 0.0)))
            }
            "ImageRectOffset" | "ImageRectSize" => {
                return Some(crate::roblox_data::mk_vec2(i, 0.0, 0.0))
            }
            "SliceScale" => return Some(Value::Num(1.0)),
            "TextXAlignment" => return Some(enum_item(i, "TextXAlignment", "Center")),
            "TextYAlignment" => return Some(enum_item(i, "TextYAlignment", "Center")),
            "TextTruncate" => return Some(enum_item(i, "TextTruncate", "None")),
            "AutoButtonColor" => return Some(Value::Bool(true)),
            "Selectable" => return Some(Value::Bool(true)),
            "Active" => return Some(Value::Bool(false)),
            "BorderMode" => return Some(enum_item(i, "BorderMode", "Outline")),
            "AutomaticSize" => return Some(enum_item(i, "AutomaticSize", "None")),
            "ClearTextOnFocus" => return Some(Value::Bool(true)),
            "MultiLine" => return Some(Value::Bool(false)),
            "TextEditable" => return Some(Value::Bool(true)),
            _ => {}
        }
    }
    if is_a(class, "Humanoid") {
        match name {
            "Health" | "MaxHealth" => return Some(Value::Num(100.0)),
            "WalkSpeed" => return Some(Value::Num(16.0)),
            "JumpPower" => return Some(Value::Num(50.0)),
            "JumpHeight" => return Some(Value::Num(7.2)),
            "HipHeight" => return Some(Value::Num(2.0)),
            "NameDisplayDistance" | "HealthDisplayDistance" => return Some(Value::Num(100.0)),
            "MoveDirection" => return Some(crate::roblox_data::mk_vec3(i, 0.0, 0.0, 0.0)),
            "DisplayName" => return Some(Value::string(String::new())),
            "AutoRotate" | "PlatformStand" | "Sit" | "Jump" => return Some(Value::Bool(false)),
            "RootPart" | "Character" => return Some(Value::Nil),
            "HumanoidState" => return Some(enum_item(i, "HumanoidStateType", "Running")),
            _ => {}
        }
    }
    match class {
        "Player" => match name {
            "DisplayName" => return Some(Value::string(String::new())),
            "UserId" | "AccountAge" | "CharacterAppearanceId" | "FollowUserId" => {
                return Some(Value::Int(0))
            }
            "Character" | "Team" => return Some(Value::Nil),
            "MembershipType" => return Some(enum_item(i, "MembershipType", "None")),
            "Neutral" | "CanLoadCharacterAppearance" | "HasVerifiedBadge" => {
                return Some(Value::Bool(false))
            }
            _ => {}
        },
        "Players" => match name {
            "LocalPlayer" => return Some(Value::Nil),
            "MaxPlayers" | "PlayerCount" => return Some(Value::Int(0)),
            "RespawnTime" => return Some(Value::Num(5.0)),
            "CharacterAutoLoads" => return Some(Value::Bool(true)),
            _ => {}
        },
        "Camera" => match name {
            "CFrame" | "Focus" | "CoordinateFrame" => {
                return Some(crate::roblox_data::mk_cframe(
                    i,
                    [0.0; 3],
                    crate::roblox_data::identity_rot(),
                ))
            }
            "FieldOfView" => return Some(Value::Num(70.0)),
            "CameraType" => return Some(enum_item(i, "CameraType", "Custom")),
            "CameraSubject" => return Some(Value::Nil),
            "ViewportSize" => return Some(crate::roblox_data::mk_vec2(i, 1920.0, 1080.0)),
            "HeadLocked" => return Some(Value::Bool(true)),
            "HeadScale" => return Some(Value::Num(1.0)),
            _ => {}
        },
        "Workspace" => match name {
            "CurrentCamera" => {
                let cam = ensure_camera(i);
                return Some(instance_value(i, &cam));
            }
            "Gravity" => return Some(Value::Num(196.2)),
            "StreamingEnabled" => return Some(Value::Bool(false)),
            "FallenPartsDestroyHeight" => return Some(Value::Num(-500.0)),
            "Terrain" => {
                let terrain = i.world.borrow_mut().new_instance("Terrain", "Terrain");
                if let Some(ws) = i.world.borrow_mut().workspace.clone() {
                    Instance::set_parent(&terrain, Some(&ws));
                }
                return Some(instance_value(i, &terrain));
            }
            _ => {}
        },
        "Lighting" => match name {
            "Brightness" => return Some(Value::Num(1.0)),
            "ClockTime" => return Some(Value::Num(14.0)),
            "TimeOfDay" => return Some(Value::string("14:00:00".to_string())),
            "GeographicLatitude" => return Some(Value::Num(41.733)),
            "FogEnd" => return Some(Value::Num(100000.0)),
            "FogStart" => return Some(Value::Num(0.0)),
            "FogColor" | "Ambient" | "OutdoorsAmbient" => {
                return Some(crate::roblox_data::mk_color3(
                    i,
                    192.0 / 255.0,
                    192.0 / 255.0,
                    192.0 / 255.0,
                ))
            }
            "GlobalShadows" => return Some(Value::Bool(true)),
            "EnvironmentDiffuseScale" | "EnvironmentSpecularScale" | "ExposureCompensation" => {
                return Some(Value::Num(0.0))
            }
            "ShadowSoftness" => return Some(Value::Num(0.2)),
            "Technology" => return Some(enum_item(i, "Technology", "Future")),
            _ => {}
        },
        "DataModel" => match name {
            // The host identity is deliberately configurable: a loader that
            // branches on its place or universe observes the request's value in
            // the probe and in verification instead of a hardcoded zero.
            "PlaceId" => return Some(Value::Int(i.config.place_id)),
            "GameId" => return Some(Value::Int(i.config.game_id)),
            "CreatorId" | "PrivateServerOwnerId" | "MaxPlayers" => {
                return Some(Value::Int(0))
            }
            "PlaceVersion" => return Some(Value::Int(1)),
            "PrivateServerId" | "JobId" => return Some(Value::string(String::new())),
            "CreatorType" => return Some(enum_item(i, "CreatorType", "User")),
            _ => {}
        },
        "Attachment" => match name {
            "Position" | "Orientation" | "WorldPosition" | "Axis" => {
                return Some(crate::roblox_data::mk_vec3(
                    i,
                    if name == "Axis" { 0.0 } else { 0.0 },
                    if name == "Axis" { 0.0 } else { 0.0 },
                    if name == "Axis" { 1.0 } else { 0.0 },
                ))
            }
            "SecondaryAxis" => return Some(crate::roblox_data::mk_vec3(i, 0.0, 1.0, 0.0)),
            "WorldCFrame" | "CFrame" => {
                return Some(crate::roblox_data::mk_cframe(
                    i,
                    [0.0; 3],
                    crate::roblox_data::identity_rot(),
                ))
            }
            _ => {}
        },
        "Model" => match name {
            "PrimaryPart" => return Some(Value::Nil),
            "WorldPivot" => {
                return Some(crate::roblox_data::mk_cframe(
                    i,
                    [0.0; 3],
                    crate::roblox_data::identity_rot(),
                ))
            }
            _ => {}
        },
        "Sound" => match name {
            "Volume" => return Some(Value::Num(0.5)),
            "PlaybackSpeed" => return Some(Value::Num(1.0)),
            "SoundId" | "Texture" => return Some(Value::string(String::new())),
            "TimePosition" => return Some(Value::Num(0.0)),
            "Playing" | "Looped" | "PlayOnRemove" => return Some(Value::Bool(false)),
            "RollOffMode" => return Some(enum_item(i, "RollOffMode", "Inverse")),
            "RollOffMinDistance" => return Some(Value::Num(10.0)),
            "RollOffMaxDistance" => return Some(Value::Num(10000.0)),
            "EmitterSize" => return Some(Value::Num(10.0)),
            _ => {}
        },
        "Tool" => match name {
            "RequiresHandle" | "CanBeDropped" | "Enabled" => return Some(Value::Bool(true)),
            "TextureId" | "ToolTip" => return Some(Value::string(String::new())),
            "Grip" => {
                return Some(crate::roblox_data::mk_cframe(
                    i,
                    [0.0; 3],
                    crate::roblox_data::identity_rot(),
                ))
            }
            "Equipped" => return Some(Value::Bool(false)),
            _ => {}
        },
        "ProximityPrompt" => match name {
            "Enabled" | "ClickablePrompt" | "RequiresLineOfSight" => return Some(Value::Bool(true)),
            "ActionText" => return Some(Value::string("Interact".to_string())),
            "ObjectText" => return Some(Value::string(String::new())),
            "MaxActivationDistance" => return Some(Value::Num(10.0)),
            "HoldDuration" => return Some(Value::Num(0.0)),
            "KeyboardKeyCode" => return Some(enum_item(i, "KeyCode", "E")),
            "GamepadKeyCode" => return Some(enum_item(i, "KeyCode", "ButtonX")),
            "Style" => return Some(enum_item(i, "ProximityPromptStyle", "Default")),
            "UIOffset" => return Some(crate::roblox_data::mk_vec2(i, 0.0, 0.0)),
            _ => {}
        },
        "ClickDetector" => match name {
            "MaxActivationDistance" => return Some(Value::Num(32.0)),
            "CursorIcon" => return Some(Value::string(String::new())),
            _ => {}
        },
        "Highlight" => match name {
            "Enabled" => return Some(Value::Bool(true)),
            "FillColor" | "OutlineColor" => {
                return Some(crate::roblox_data::mk_color3(i, 1.0, 0.0, 0.0))
            }
            "FillTransparency" => return Some(Value::Num(0.5)),
            "OutlineTransparency" => return Some(Value::Num(0.0)),
            "DepthMode" => return Some(enum_item(i, "HighlightDepthMode", "AlwaysOnTop")),
            "Adornee" => return Some(Value::Nil),
            _ => {}
        },
        "Beam" => match name {
            "Enabled" => return Some(Value::Bool(true)),
            "Color" => {
                return Some(crate::roblox_data::mk_color_sequence(
                    i,
                    vec![(0.0, (1.0, 1.0, 1.0)), (1.0, (1.0, 1.0, 1.0))],
                ))
            }
            "Transparency" => {
                return Some(crate::roblox_data::mk_number_sequence(
                    i,
                    vec![(0.0, 0.0, 0.0), (1.0, 0.0, 0.0)],
                ))
            }
            "Width0" | "Width1" | "TextureLength" => return Some(Value::Num(1.0)),
            "LightEmission" | "CurveSize0" | "CurveSize1" => return Some(Value::Num(0.0)),
            "Texture" => return Some(Value::string(String::new())),
            "FaceCamera" => return Some(Value::Bool(true)),
            "Segments" => return Some(Value::Int(10)),
            "Attachment0" | "Attachment1" => return Some(Value::Nil),
            _ => {}
        },
        "Trail" => match name {
            "Enabled" => return Some(Value::Bool(true)),
            "Color" => {
                return Some(crate::roblox_data::mk_color_sequence(
                    i,
                    vec![(0.0, (1.0, 1.0, 1.0)), (1.0, (1.0, 1.0, 1.0))],
                ))
            }
            "Transparency" => {
                return Some(crate::roblox_data::mk_number_sequence(
                    i,
                    vec![(0.0, 0.0, 0.0), (1.0, 0.0, 0.0)],
                ))
            }
            "LightEmission" => return Some(Value::Num(0.0)),
            "Lifetime" => return Some(Value::Num(2.0)),
            "MinLength" => return Some(Value::Num(0.1)),
            "WidthScale" => return Some(Value::Num(1.0)),
            "Texture" => return Some(Value::string(String::new())),
            "FaceCamera" => return Some(Value::Bool(false)),
            "Attachment0" | "Attachment1" => return Some(Value::Nil),
            _ => {}
        },
        "ParticleEmitter" => match name {
            "Enabled" => return Some(Value::Bool(true)),
            "Rate" => return Some(Value::Num(20.0)),
            "Texture" => return Some(Value::string(String::new())),
            "LightEmission" => return Some(Value::Num(0.0)),
            "EmissionDirection" => return Some(enum_item(i, "NormalId", "Top")),
            "Drag" => return Some(Value::Num(0.0)),
            "Acceleration" => return Some(crate::roblox_data::mk_vec3(i, 0.0, 0.0, 0.0)),
            "SpreadAngle" => return Some(crate::roblox_data::mk_vec2(i, 0.0, 0.0)),
            "Color" => {
                return Some(crate::roblox_data::mk_color_sequence(
                    i,
                    vec![(0.0, (1.0, 1.0, 1.0)), (1.0, (1.0, 1.0, 1.0))],
                ))
            }
            "Size" => {
                return Some(crate::roblox_data::mk_number_sequence(
                    i,
                    vec![(0.0, 1.0, 0.0), (1.0, 1.0, 0.0)],
                ))
            }
            "Transparency" | "Squash" => {
                return Some(crate::roblox_data::mk_number_sequence(
                    i,
                    vec![(0.0, 0.0, 0.0), (1.0, 0.0, 0.0)],
                ))
            }
            "Lifetime" => {
                return Some(crate::roblox_data::mk_number_range_value(i, 2.0, 2.0))
            }
            "Rotation" => {
                return Some(crate::roblox_data::mk_number_range_value(i, 0.0, 0.0))
            }
            "Speed" => return Some(crate::roblox_data::mk_number_range_value(i, 1.0, 1.0)),
            _ => {}
        },
        "ScreenGui" | "SurfaceGui" | "BillboardGui" => match name {
            "Enabled" => return Some(Value::Bool(true)),
            "IgnoreGuiInset" => return Some(Value::Bool(false)),
            "ResetOnSpawn" => return Some(Value::Bool(true)),
            "AlwaysOnTop" => return Some(Value::Bool(false)),
            "DisplayOrder" => return Some(Value::Int(0)),
            "ZIndexBehavior" => return Some(enum_item(i, "ZIndexBehavior", "Sibling")),
            _ => {}
        },
        "Team" => match name {
            "TeamColor" => return Some(crate::roblox_data::brickcolor_by_name(i, "White")),
            "AutoAssignable" => return Some(Value::Bool(true)),
            _ => {}
        },
        "Folder" | "Configuration" => {}
        _ => {}
    }
    None
}

// ---------------------------------------------------------------------------
// Instance constructors and globals
// ---------------------------------------------------------------------------

const KNOWN_CLASSES: &[&str] = &[
    "Part", "WedgePart", "CornerWedgePart", "MeshPart", "TrussPart", "Seat",
    "SpawnLocation", "UnionOperation", "NegateOperation", "PartOperation", "Terrain",
    "Model", "Folder", "Configuration", "Script", "LocalScript", "ModuleScript",
    "Humanoid", "Animator", "AnimationController", "Animation", "Camera", "Lighting",
    "Workspace", "Sound", "ClickDetector", "ProximityPrompt", "Highlight", "Beam",
    "Trail", "ParticleEmitter", "RemoteEvent", "RemoteFunction", "UnreliableRemoteEvent",
    "BindableEvent", "BindableFunction", "Team", "Teams", "Tool", "HopperBin",
    "IntValue", "NumberValue", "StringValue", "BoolValue", "ObjectValue", "CFrameValue",
    "Vector3Value", "Color3Value", "BrickColorValue", "RayValue", "NumberSequenceValue",
    "ColorSequenceValue", "NumberRangeValue", "Attachment", "Bone", "Decal", "Texture",
    "SurfaceAppearance", "Sky", "Atmosphere", "Clouds", "PointLight", "SpotLight",
    "SurfaceLight", "ScreenGui", "SurfaceGui", "BillboardGui", "Frame", "TextLabel",
    "TextButton", "TextBox", "ImageLabel", "ImageButton", "ScrollingFrame",
    "ViewportFrame", "CanvasGroup", "VideoFrame", "UIGridLayout", "UIListLayout",
    "UIPadding", "UICorner", "UIStroke", "UIScale", "UIAspectRatioConstraint",
    "UISizeConstraint", "UITextSizeConstraint", "Player", "Players", "Backpack",
    "PlayerGui", "PlayerScripts", "StarterGear", "CoreGui", "Selection",
];

fn known_class(class: &str) -> bool {
    KNOWN_CLASSES.contains(&class) || SERVICE_NAMES.contains(&class)
}

fn rb_instance_new(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let class = expect_string(&arg(&args, 0), "Instance.new", 1)?;
    let class = String::from_utf8_lossy(&class).into_owned();
    if class.is_empty() {
        return Err(lua_err("Instance.new: class name expected"));
    }
    if class == "DataModel" {
        return Err(lua_err("Instance.new: DataModel cannot be created"));
    }
    if !known_class(&class) {
        i.note_simulated(&format!("Instance.new({class}) class is not modeled"));
    }
    let inst = i.world.borrow_mut().new_instance(&class, &class);
    if let Some(parent) = args.get(1).and_then(as_instance) {
        set_parent_with_events(i, &inst, Some(parent));
    }
    Ok(vec![instance_value(i, &inst)])
}

fn rb_instance_from_existing(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let source = as_instance(&arg(&args, 0)).ok_or_else(|| lua_err("Instance.fromExisting: Instance expected"))?;
    let (class, name, props, attrs) = {
        let b = source.borrow();
        (b.class.clone(), b.name.clone(), b.props.clone(), b.attributes.clone())
    };
    let inst = i.world.borrow_mut().new_instance(&class, &name);
    {
        let mut c = inst.borrow_mut();
        c.props = props;
        c.attributes = attrs;
    }
    Ok(vec![instance_value(i, &inst)])
}

fn rb_ray_new(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let origin = crate::roblox_data::as_vec3(&arg(&args, 0))
        .ok_or_else(|| lua_err("Ray.new: Vector3 expected for origin"))?;
    let dir = crate::roblox_data::as_vec3(&arg(&args, 1))
        .ok_or_else(|| lua_err("Ray.new: Vector3 expected for direction"))?;
    let len = (dir.0 * dir.0 + dir.1 * dir.1 + dir.2 * dir.2).sqrt();
    let unit = if len > 1e-9 { (dir.0 / len, dir.1 / len, dir.2 / len) } else { (0.0, 0.0, 0.0) };
    Ok(vec![crate::roblox_data::mk_ray(i, origin, dir, unit)])
}

fn instance_tostring(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let inst = as_instance(&arg(&args, 0)).ok_or_else(|| lua_err("__tostring: Instance expected"))?;
    Ok(vec![Value::string(full_name(&inst))])
}

fn enum_tostring(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let text = match arg(&args, 0) {
        Value::UserData(u) => match &u.kind {
            UserDataKind::EnumItem { enum_name, item, .. } => format!("Enum.{enum_name}.{item}"),
            UserDataKind::EnumCategory(cat) => format!("Enum.{cat}"),
            UserDataKind::Opaque { kind, .. } => kind.clone(),
            _ => "Enum".to_string(),
        },
        _ => "Enum".to_string(),
    };
    Ok(vec![Value::string(text)])
}

fn signal_tostring(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let text = match arg(&args, 0) {
        Value::UserData(u) => match &u.kind {
            UserDataKind::Signal(sig) => format!("signal {}", sig.name),
            _ => "RBXScriptSignal".to_string(),
        },
        _ => "RBXScriptSignal".to_string(),
    };
    Ok(vec![Value::string(text)])
}

fn connection_tostring(_i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    Ok(vec![Value::string("RBXScriptConnection".to_string())])
}

// ---------------------------------------------------------------------------
// Task scheduler and global helpers
// ---------------------------------------------------------------------------

fn advance_clock(i: &mut Interp, dt: f64) -> LuaResult<()> {
    i.world.borrow_mut().clock += dt.max(0.0);
    let mut ran = 0usize;
    loop {
        let task = match i.world.borrow_mut().pop_task() {
            Some(t) => t,
            None => break,
        };
        if task.delay > i.world.borrow_mut().clock {
            i.world.borrow_mut().tasks.push(task);
            break;
        }
        if ran >= 100_000 {
            return Err(Flow::Error(LuaError::fatal(ErrorKind::Budget, "wait task budget exhausted")));
        }
        ran += 1;
        match i.call_value(&task.func, task.args) {
            Ok(_) => {}
            Err(Flow::Error(e)) if !e.fatal => {
                i.write_stdout(format!("[task error] {}\n", e.message).as_bytes())?;
            }
            Err(other) => return Err(other),
        }
    }
    Ok(())
}

fn rb_task_spawn(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let func = arg(&args, 0);
    if func.as_function().is_none() {
        return Err(lua_err("task.spawn: function expected"));
    }
    i.world.borrow_mut().schedule(0.0, func.clone(), args.iter().skip(1).cloned().collect());
    Ok(vec![thread_value(i, func)])
}

fn rb_task_defer(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    rb_task_spawn(i, args)
}

fn rb_task_delay(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let delay = arg(&args, 0).as_f64().unwrap_or(0.0);
    let func = arg(&args, 1);
    if func.as_function().is_none() {
        return Err(lua_err("task.delay: function expected"));
    }
    i.world.borrow_mut().schedule(delay, func, args.iter().skip(2).cloned().collect());
    Ok(Vec::new())
}

fn rb_task_wait(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let dt = arg(&args, 0).as_f64().unwrap_or(0.0).max(0.0);
    advance_clock(i, dt)?;
    Ok(vec![Value::Num(dt), Value::Num(dt)])
}

fn rb_task_cancel(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let func = match arg(&args, 0) {
        Value::Thread(t) => t.borrow().func.clone(),
        _ => return Err(lua_err("task.cancel: thread expected")),
    };
    let id = func.identity();
    i.world.borrow_mut().tasks.retain(|t| t.func.identity() != id);
    i.note_simulated("task.cancel affects only tasks that have not started");
    Ok(Vec::new())
}

fn rb_task_noop(_i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    Ok(Vec::new())
}

fn rb_wait(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    rb_task_wait(i, args)
}

fn rb_spawn(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let func = arg(&args, 0);
    if func.as_function().is_none() {
        return Err(lua_err("spawn: function expected"));
    }
    i.world.borrow_mut().schedule(0.0, func, args.iter().skip(1).cloned().collect());
    Ok(Vec::new())
}

fn rb_delay(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let delay = arg(&args, 0).as_f64().unwrap_or(0.0);
    let func = arg(&args, 1);
    if func.as_function().is_none() {
        return Err(lua_err("delay: function expected"));
    }
    i.world.borrow_mut().schedule(delay, func, args.iter().skip(2).cloned().collect());
    Ok(Vec::new())
}

fn rb_tick(i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    Ok(vec![Value::Num(1_700_000_000.0 + i.world.borrow_mut().clock)])
}

fn rb_time(i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    Ok(vec![Value::Num(i.world.borrow_mut().clock)])
}

fn rb_typeof(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    if args.is_empty() {
        // Roblox reports the same bare missing argument as the Luau builtin.
        return Err(lua_err("missing argument #1"));
    }
    let name = i.typeof_value(&arg(&args, 0));
    Ok(vec![Value::string(name)])
}

fn rb_warn(i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let mut parts = Vec::with_capacity(args.len());
    for v in &args {
        parts.push(i.tostring_value(v)?);
    }
    i.write_stdout(format!("[warn] {}\n", parts.join(" ")).as_bytes())?;
    Ok(Vec::new())
}

fn rb_printidentity(_i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    Ok(Vec::new())
}

fn rb_settings_flag(_i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    Ok(vec![Value::Bool(false)])
}

fn rb_settings_service(i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let t = i.table_ref(vec![]);
    i.note_simulated("settings():GetService returns an empty settings table");
    Ok(vec![Value::Table(t)])
}

fn rb_settings(i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let t = i.table_ref(vec![]);
    i.register_in(&t, "GetFFlag", rb_settings_flag);
    i.register_in(&t, "GetFVariable", rb_settings_flag);
    i.register_in(&t, "GetService", rb_settings_service);
    i.note_simulated("settings() returns a stub configuration object");
    Ok(vec![Value::Table(t)])
}

fn rb_version(_i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    Ok(vec![Value::string("version-baka-simulation".to_string())])
}

fn rb_getgenv(i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    Ok(vec![Value::Table(i.globals.clone())])
}

fn rb_getreg(i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    i.note_simulated("getreg returns an empty registry table");
    Ok(vec![Value::table()])
}

fn rb_empty_table(_i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    Ok(vec![Value::table()])
}

fn rb_getinstances(i: &mut Interp, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let mut values: Vec<(u64, Value)> = i
        .world
        .borrow_mut()
        .instance_values
        .iter()
        .map(|(id, v)| (*id, v.clone()))
        .collect();
    values.sort_by_key(|(id, _)| *id);
    let mut table = Table::new();
    for (n, (_, v)) in values.into_iter().enumerate() {
        table.set_int(n as i64 + 1, v);
    }
    Ok(vec![Value::Table(Rc::new(RefCell::new(table)))])
}

fn rb_cloneref(_i: &mut Interp, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    Ok(vec![arg(&args, 0)])
}

// ---------------------------------------------------------------------------
// Method dispatch
// ---------------------------------------------------------------------------

fn arg(args: &[Value], n: usize) -> Value {
    args.get(n).cloned().unwrap_or(Value::Nil)
}

fn str_arg(args: &[Value], n: usize, fname: &str) -> LuaResult<String> {
    let v = arg(args, n);
    let s = expect_string(&v, fname, n + 2)?;
    Ok(String::from_utf8_lossy(&s).into_owned())
}

fn method(i: &mut Interp, state: &mut Vec<Value>, args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let name = state.first().and_then(|v| v.as_string_lossy()).unwrap_or_default();
    let receiver = args.first().cloned().unwrap_or(Value::Nil);
    let rest: Vec<Value> = if args.is_empty() { Vec::new() } else { args[1..].to_vec() };
    match &receiver {
        Value::UserData(u) => match &u.kind {
            UserDataKind::Instance(inst) => instance_method(i, inst.clone(), &name, &rest),
            UserDataKind::Signal(sig) => signal_method(i, sig.clone(), &name, &rest),
            UserDataKind::Connection { signal, id } => connection_method(signal.clone(), *id, &name),
            UserDataKind::EnumCategory(cat) => enum_category_method(i, cat, &name),
            UserDataKind::Opaque { kind, fields } => {
                if matches!(
                    kind.as_str(),
                    "Tween" | "DataStore" | "Path" | "AnimationTrack"
                        | "DataStorePage" | "Mouse"
                ) {
                    opaque_method(i, kind, fields, &name, &rest)
                } else {
                    Err(lua_err(format!("{kind}:{name} is not implemented")))
                }
            }
            _ => crate::roblox_data::method(i, state, args),
        },
        _ => Err(lua_err(format!("{name}: method requires a Roblox object"))),
    }
}

fn signal_method(i: &mut Interp, sig: Rc<Signal>, name: &str, args: &[Value]) -> LuaResult<Vec<Value>> {
    match name {
        "Connect" | "Once" | "ConnectParallel" => {
            let func = arg(args, 0);
            if func.as_function().is_none() {
                return Err(lua_err(format!("{name}: function expected")));
            }
            let id = i.world.borrow_mut().conn_seq;
            i.world.borrow_mut().conn_seq += 1;
            sig.handlers.borrow_mut().push(SignalHandler { func, once: name == "Once", id });
            let mt = i.world.borrow_mut().mts.get("RBXScriptConnection").cloned();
            Ok(vec![Value::UserData(Rc::new(UserData {
                kind: UserDataKind::Connection { signal: sig, id },
                metatable: RefCell::new(mt),
            }))])
        }
        "Wait" => {
            i.note_simulated("RBXScriptSignal:Wait does not block in the analysis runtime");
            Ok(Vec::new())
        }
        _ => Err(lua_err(format!("RBXScriptSignal:{name} is not implemented"))),
    }
}

fn connection_method(sig: Rc<Signal>, id: u64, name: &str) -> LuaResult<Vec<Value>> {
    match name {
        "Disconnect" => {
            sig.handlers.borrow_mut().retain(|h| h.id != id);
            Ok(Vec::new())
        }
        _ => Err(lua_err(format!("RBXScriptConnection:{name} is not implemented"))),
    }
}

fn enum_category_method(i: &mut Interp, cat: &str, name: &str) -> LuaResult<Vec<Value>> {
    match name {
        "GetEnumItems" => {
            let mut table = Table::new();
            match enum_items(cat) {
                Some(items) => {
                    for (n, (item, _)) in items.iter().enumerate() {
                        table.set_int(n as i64 + 1, enum_item(i, cat, item));
                    }
                }
                None => i.note_simulated(&format!("Enum.{cat} is not modeled")),
            }
            Ok(vec![Value::Table(Rc::new(RefCell::new(table)))])
        }
        "GetName" => Ok(vec![Value::from_str(cat)]),
        _ => Err(lua_err(format!("Enum:{name} is not implemented"))),
    }
}

fn instance_method(i: &mut Interp, inst: InstanceRef, name: &str, args: &[Value]) -> LuaResult<Vec<Value>> {
    let class = inst.borrow().class.clone();
    match name {
        "GetChildren" => Ok(vec![children_of(i, &inst)]),
        "GetDescendants" => Ok(vec![descendants_of(i, &inst)]),
        "FindFirstChild" => {
            let target = str_arg(args, 0, "FindFirstChild")?;
            let recursive = arg(args, 1).truthy();
            let found = if recursive { descendant_named(&inst, &target) } else { child_named(&inst, &target) };
            Ok(vec![found.map(|c| instance_value(i, &c)).unwrap_or(Value::Nil)])
        }
        "FindFirstChildOfClass" => {
            let target = str_arg(args, 0, "FindFirstChildOfClass")?;
            let found = first_of_class(&inst, &target, false);
            Ok(vec![found.map(|c| instance_value(i, &c)).unwrap_or(Value::Nil)])
        }
        "FindFirstChildWhichIsA" => {
            let target = str_arg(args, 0, "FindFirstChildWhichIsA")?;
            let recursive = arg(args, 1).truthy();
            let found = first_which_is_a(&inst, &target, recursive);
            Ok(vec![found.map(|c| instance_value(i, &c)).unwrap_or(Value::Nil)])
        }
        "WaitForChild" => {
            let target = str_arg(args, 0, "WaitForChild")?;
            match child_named(&inst, &target) {
                Some(c) => Ok(vec![instance_value(i, &c)]),
                None => {
                    i.note_simulated("Instance:WaitForChild returned nil instead of yielding");
                    Ok(vec![Value::Nil])
                }
            }
        }
        "IsA" => {
            let target = str_arg(args, 0, "IsA")?;
            Ok(vec![Value::Bool(is_a(&class, &target))])
        }
        "Destroy" => {
            destroy_tree(i, &inst);
            Ok(vec![])
        }
        "ClearAllChildren" => {
            for child in inst.borrow().children.clone() {
                destroy_tree(i, &child);
            }
            Ok(vec![])
        }
        "Clone" => {
            let cloned = clone_tree(i, &inst);
            Ok(vec![instance_value(i, &cloned)])
        }
        "GetAttribute" => {
            let key = str_arg(args, 0, "GetAttribute")?;
            let v = inst.borrow().attributes.get(&key).cloned().unwrap_or(Value::Nil);
            Ok(vec![v])
        }
        "SetAttribute" => {
            let key = str_arg(args, 0, "SetAttribute")?;
            let value = arg(args, 1);
            if value.is_nil() {
                inst.borrow_mut().attributes.remove(&key);
            } else {
                inst.borrow_mut().attributes.insert(key.clone(), value);
            }
            fire_signal_by_name(i, &inst, "AttributeChanged", vec![Value::from_str(&key)]);
            fire_signal_by_name(i, &inst, "Changed", vec![Value::from_str(&key)]);
            let sig = Instance::signal(&inst, &format!("__attr:{key}"));
            fire_signal(i, &sig, vec![]);
            Ok(vec![])
        }
        "GetAttributes" => {
            let attrs = inst.borrow().attributes.clone();
            let mut table = Table::new();
            for (k, v) in attrs {
                table.set_str(&k, v);
            }
            Ok(vec![Value::Table(Rc::new(RefCell::new(table)))])
        }
        "GetAttributeChangedSignal" => {
            let key = str_arg(args, 0, "GetAttributeChangedSignal")?;
            let sig = Instance::signal(&inst, &format!("__attr:{key}"));
            Ok(vec![signal_value(i, &sig)])
        }
        "GetPropertyChangedSignal" => {
            let key = str_arg(args, 0, "GetPropertyChangedSignal")?;
            let sig = Instance::signal(&inst, &format!("__prop:{key}"));
            Ok(vec![signal_value(i, &sig)])
        }
        "FindFirstAncestor" => {
            let target = str_arg(args, 0, "FindFirstAncestor")?;
            let mut cur = inst.borrow().parent.as_ref().and_then(|w| w.upgrade());
            while let Some(p) = cur {
                if p.borrow().name == target {
                    return Ok(vec![instance_value(i, &p)]);
                }
                cur = p.borrow().parent.as_ref().and_then(|w| w.upgrade());
            }
            Ok(vec![Value::Nil])
        }
        "FindFirstAncestorOfClass" | "FindFirstAncestorWhichIsA" => {
            let target = str_arg(args, 0, name)?;
            let mut cur = inst.borrow().parent.as_ref().and_then(|w| w.upgrade());
            while let Some(p) = cur {
                if is_a(&p.borrow().class, &target) {
                    return Ok(vec![instance_value(i, &p)]);
                }
                cur = p.borrow().parent.as_ref().and_then(|w| w.upgrade());
            }
            Ok(vec![Value::Nil])
        }
        "GetFullName" => Ok(vec![Value::string(full_name(&inst))]),
        "IsDescendantOf" => {
            let other = as_instance(&arg(args, 0)).ok_or_else(|| lua_err("IsDescendantOf: Instance expected"))?;
            let mut cur = inst.borrow().parent.as_ref().and_then(|w| w.upgrade());
            while let Some(p) = cur {
                if Rc::ptr_eq(&p, &other) {
                    return Ok(vec![Value::Bool(true)]);
                }
                cur = p.borrow().parent.as_ref().and_then(|w| w.upgrade());
            }
            Ok(vec![Value::Bool(false)])
        }
        "GetService" | "FindService" => {
            if class != "DataModel" {
                return Err(lua_err(format!("{name} is not a valid member of {class}")));
            }
            let target = str_arg(args, 0, name)?;
            if name == "FindService" {
                let found = i.world.borrow_mut().services.get(&target).cloned();
                return Ok(vec![found.map(|s| instance_value(i, &s)).unwrap_or(Value::Nil)]);
            }
            let svc = get_or_create_service(i, &target)?;
            Ok(vec![instance_value(i, &svc)])
        }
        "GetPlayers" | "GetAllPlayers" => {
            if class != "Players" {
                return Err(lua_err(format!("{name} is not a valid member of {class}")));
            }
            let mut table = Table::new();
            let mut n = 0i64;
            for child in inst.borrow().children.clone() {
                if is_a(&child.borrow().class, "Player") {
                    n += 1;
                    table.set_int(n, instance_value(i, &child));
                }
            }
            Ok(vec![Value::Table(Rc::new(RefCell::new(table)))])
        }
        "GetPlayerFromCharacter" => Ok(vec![Value::Nil]),
        "GetRankInGroup" => Ok(vec![Value::Int(0)]),
        "GetRoleInGroup" => Ok(vec![Value::from_str("Guest")]),
        "IsInGroup" => Ok(vec![Value::Bool(false)]),
        "Kick" => {
            i.note_simulated("Player:Kick has no effect in the analysis runtime");
            Ok(vec![])
        }
        "GetNetworkPing" => Ok(vec![Value::Num(0.0)]),
        "GetMouse" => {
            let mut fields = BTreeMap::new();
            fields.insert("X".to_string(), Value::Int(0));
            fields.insert("Y".to_string(), Value::Int(0));
            fields.insert("Target".to_string(), Value::Nil);
            fields.insert("UnitRay".to_string(), Value::Nil);
            Ok(vec![opaque_value(i, "Mouse", fields)])
        }
        "LoadCharacter" => {
            i.note_simulated("Player:LoadCharacter is not simulated");
            Ok(vec![])
        }
        "FireServer" | "FireClient" | "FireAllClients" | "InvokeServer" | "InvokeClient" => {
            i.note_simulated(&format!("{class}:{name} is recorded but not delivered"));
            i.trace.borrow_mut().push(TraceKind::Signal, i.line, format!("{class}:{name}"), None);
            Ok(vec![])
        }
        "Fire" => {
            if class != "BindableEvent" {
                return Err(lua_err(format!("Fire is not a valid member of {class}")));
            }
            fire_signal_by_name(i, &inst, "Event", args.to_vec());
            Ok(vec![])
        }
        "Invoke" => {
            if class != "BindableFunction" {
                return Err(lua_err(format!("Invoke is not a valid member of {class}")));
            }
            let handler = inst.borrow().props.get("OnInvoke").cloned().unwrap_or(Value::Nil);
            if handler.is_nil() {
                i.note_simulated("BindableFunction:Invoke without OnInvoke returns nil");
                return Ok(vec![Value::Nil]);
            }
            i.call_value(&handler, args.to_vec())
        }
        "JSONEncode" => {
            let v = arg(args, 0);
            let json = crate::roblox_json::to_json_compatible(i, &v, 0)?;
            Ok(vec![Value::string(json.to_string())])
        }
        "JSONDecode" => {
            let text = str_arg(args, 0, "JSONDecode")?;
            let parsed: serde_json::Value = serde_json::from_str(&text)
                .map_err(|e| lua_err(format!("JSONDecode: {e}")))?;
            Ok(vec![crate::roblox_json::from_json(i, &parsed)])
        }
        "GenerateGUID" => {
            let wrap = match args.first() {
                None | Some(Value::Nil) => true,
                Some(v) => v.truthy(),
            };
            let a = i.rng_next();
            let b = i.rng_next();
            let text = format!(
                "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
                (a >> 32) as u32,
                (a >> 16) as u16,
                a as u16,
                (b >> 48) as u16,
                b & 0xFFFF_FFFF_FFFF
            );
            Ok(vec![Value::string(if wrap { format!("{{{text}}}") } else { text })])
        }
        "UrlEncode" => {
            let text = str_arg(args, 0, "UrlEncode")?;
            let mut out = String::with_capacity(text.len());
            for byte in text.bytes() {
                if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
                    out.push(byte as char);
                } else {
                    out.push_str(&format!("%{byte:02X}"));
                }
            }
            Ok(vec![Value::string(out)])
        }
        "GetAsync" | "PostAsync" | "RequestAsync" => Err(i.unsupported_api(&format!("HttpService:{name}"))),
        "GetTags" => {
            let tags = instance_tags(&inst);
            let mut table = Table::new();
            for (n, tag) in tags.iter().enumerate() {
                table.set_int(n as i64 + 1, Value::from_str(tag));
            }
            Ok(vec![Value::Table(Rc::new(RefCell::new(table)))])
        }
        "GetTagged" => {
            let tag = str_arg(args, 0, "GetTagged")?;
            let mut table = Table::new();
            let mut n = 0i64;
            let mut values: Vec<(u64, Value)> =
                i.world.borrow_mut().instance_values.iter().map(|(id, v)| (*id, v.clone())).collect();
            values.sort_by_key(|(id, _)| *id);
            for (_, v) in values {
                if let Value::UserData(u) = &v {
                    if let UserDataKind::Instance(other) = &u.kind {
                        if instance_tags(other).iter().any(|t| *t == tag) {
                            n += 1;
                            table.set_int(n, v.clone());
                        }
                    }
                }
            }
            Ok(vec![Value::Table(Rc::new(RefCell::new(table)))])
        }
        "AddTag" | "RemoveTag" | "HasTag" => {
            let tag = str_arg(args, 0, name)?;
            if name == "HasTag" {
                return Ok(vec![Value::Bool(instance_tags(&inst).iter().any(|t| *t == tag))]);
            }
            let key = format!("\u{1}tag:{tag}");
            if name == "AddTag" {
                if !inst.borrow().props.contains_key(&key) {
                    inst.borrow_mut().props.insert(key, Value::Bool(true));
                    let sig = Instance::signal(&inst, "__tag_added");
                    fire_signal(i, &sig, vec![Value::from_str(&tag)]);
                }
            } else {
                inst.borrow_mut().props.remove(&key);
                let sig = Instance::signal(&inst, "__tag_removed");
                fire_signal(i, &sig, vec![Value::from_str(&tag)]);
            }
            Ok(vec![])
        }
        "GetInstanceAddedSignal" | "GetInstanceRemovedSignal" => {
            let _tag = str_arg(args, 0, name)?;
            let sig = Instance::signal(
                &inst,
                if name == "GetInstanceAddedSignal" { "__tag_added" } else { "__tag_removed" },
            );
            Ok(vec![signal_value(i, &sig)])
        }
        "AddItem" => {
            let target = arg(args, 0);
            if as_instance(&target).is_none() {
                return Err(lua_err("Debris:AddItem: Instance expected"));
            }
            let delay = arg(args, 1).as_f64().unwrap_or(0.0);
            let callback = builtin("Debris:AddItem", vec![target], debris_callback);
            i.world.borrow_mut().schedule(delay, callback, vec![]);
            Ok(vec![])
        }
        "Create" => {
            if class != "TweenService" {
                return Err(lua_err(format!("Create is not a valid member of {class}")));
            }
            let target = as_instance(&arg(args, 0))
                .ok_or_else(|| lua_err("TweenService:Create: Instance expected"))?;
            let info = arg(args, 1);
            match &info {
                Value::UserData(u) => {
                    if !matches!(u.kind, UserDataKind::TweenInfo { .. }) {
                        return Err(lua_err("TweenService:Create: TweenInfo expected"));
                    }
                }
                _ => return Err(lua_err("TweenService:Create: TweenInfo expected")),
            }
            let goal = match arg(args, 2) {
                Value::Table(t) => t,
                _ => return Err(lua_err("TweenService:Create: goal table expected")),
            };
            let completed = signal_value(i, &Instance::signal(&target, "__tween_completed"));
            let mut fields = BTreeMap::new();
            fields.insert("Instance".to_string(), instance_value(i, &target));
            fields.insert("Goal".to_string(), Value::Table(goal));
            fields.insert("TweenInfo".to_string(), info);
            fields.insert(
                "PlaybackState".to_string(),
                enum_item(i, "PlaybackState", "Begin"),
            );
            fields.insert("Completed".to_string(), completed);
            Ok(vec![opaque_value(i, "Tween", fields)])
        }
        "GetValue" => Ok(vec![Value::Num(arg(args, 1).as_f64().unwrap_or(0.0))]),
        "Play" | "Stop" | "Pause" | "Resume" => {
            if class == "Sound" {
                let playing = matches!(name, "Play" | "Resume");
                inst.borrow_mut().props.insert("Playing".into(), Value::Bool(playing));
                match name {
                    "Play" => fire_signal_by_name(i, &inst, "Played", vec![]),
                    "Stop" => fire_signal_by_name(i, &inst, "Stopped", vec![]),
                    "Pause" => fire_signal_by_name(i, &inst, "Paused", vec![]),
                    _ => fire_signal_by_name(i, &inst, "Resumed", vec![]),
                }
                return Ok(vec![]);
            }
            if class == "AnimationTrack" || class == "AnimationController" {
                return Ok(vec![]);
            }
            Err(lua_err(format!("{name} is not a valid member of {class}")))
        }
        "TweenPosition" => {
            set_instance_prop(i, &inst, "Position", arg(args, 0))?;
            complete_tween_callback(i, args, &inst, "Position");
            Ok(vec![])
        }
        "TweenSize" => {
            set_instance_prop(i, &inst, "Size", arg(args, 0))?;
            complete_tween_callback(i, args, &inst, "Size");
            Ok(vec![])
        }
        "TweenSizeAndPosition" => {
            set_instance_prop(i, &inst, "Size", arg(args, 0))?;
            set_instance_prop(i, &inst, "Position", arg(args, 1))?;
            complete_tween_callback(i, args, &inst, "SizeAndPosition");
            Ok(vec![])
        }
        "Raycast" | "FindPartOnRay" | "FindPartOnRayWithIgnoreList" | "FindPartOnRayWithWhitelist" => {
            i.note_simulated("Workspace geometry queries return no hits in the analysis runtime");
            i.trace.borrow_mut().push(TraceKind::Call, i.line, format!("{class}:{name}"), None);
            if name == "FindPartOnRay" {
                Ok(vec![Value::Nil, Value::Nil, Value::Nil])
            } else {
                Ok(vec![Value::Nil])
            }
        }
        "GetPartBoundsInBox" | "GetPartBoundsInRadius" | "GetPartsInPart" => {
            i.note_simulated("Workspace spatial queries return an empty table");
            Ok(vec![Value::table()])
        }
        "WorldToScreenPoint" | "WorldToViewportPoint" => {
            let p = match arg(args, 0) {
                Value::UserData(u) => match &u.kind {
                    UserDataKind::Vector3(x, y, z) => (*x, *y, *z),
                    _ => return Err(lua_err("WorldToScreenPoint: Vector3 expected")),
                },
                _ => return Err(lua_err("WorldToScreenPoint: Vector3 expected")),
            };
            let (v, on) = camera_project(i, &inst, p);
            Ok(vec![v, Value::Bool(on)])
        }
        "ScreenPointToRay" | "ViewportPointToRay" => {
            let x = arg(args, 0).as_f64().unwrap_or(0.0);
            let y = arg(args, 1).as_f64().unwrap_or(0.0);
            Ok(vec![camera_ray(i, &inst, x, y)])
        }
        "GetMass" => Ok(vec![Value::Num(read_prop(i, &inst, "Transparency").and_then(|v| v.as_f64()).map(|_| 0.0).unwrap_or(0.0))]),
        "GetConnectedParts" | "GetTouchingParts" | "GetJoints" => Ok(vec![Value::table()]),
        "SetNetworkOwner" | "GetNetworkOwner" | "SetNetworkOwnershipAuto" | "BreakJoints"
        | "MakeJoints" => Ok(vec![]),
        "CanSetNetworkOwnership" => {
            Ok(vec![Value::Bool(false), Value::from_str("network ownership is not simulated")])
        }
        "GetRootPart" => {
            let root = child_named(&inst, "HumanoidRootPart")
                .or_else(|| first_of_class(&inst, "BasePart", true));
            Ok(vec![root.map(|r| instance_value(i, &r)).unwrap_or(Value::Nil)])
        }
        "GetPivot" => Ok(vec![model_pivot(i, &inst)]),
        "PivotTo" | "SetPrimaryPartCFrame" => {
            let cf = match arg(args, 0) {
                Value::UserData(u) => match &u.kind {
                    UserDataKind::CFrame { .. } => arg(args, 0),
                    _ => return Err(lua_err("PivotTo: CFrame expected")),
                },
                _ => return Err(lua_err("PivotTo: CFrame expected")),
            };
            inst.borrow_mut().props.insert("WorldPivot".into(), cf.clone());
            if let Some(primary) = inst.borrow().props.get("PrimaryPart").cloned().and_then(|v| as_instance(&v)) {
                set_instance_prop(i, &primary, "CFrame", cf)?;
            }
            i.note_simulated("Model:PivotTo moves the primary part only");
            Ok(vec![])
        }
        "GetPrimaryPartCFrame" => {
            let primary = inst.borrow().props.get("PrimaryPart").cloned().and_then(|v| as_instance(&v));
            match primary {
                Some(p) => Ok(vec![read_prop(i, &p, "CFrame").unwrap_or(Value::Nil)]),
                None => Ok(vec![crate::roblox_data::mk_cframe(
                    i,
                    [0.0; 3],
                    crate::roblox_data::identity_rot(),
                )]),
            }
        }
        "GetBoundingBox" => {
            let cf = model_pivot(i, &inst);
            let size = crate::roblox_data::mk_vec3(i, 4.0, 1.0, 2.0);
            Ok(vec![cf, size])
        }
        "MoveTo" => {
            let target = crate::roblox_data::as_vec3(&arg(args, 0))
                .ok_or_else(|| lua_err("MoveTo: Vector3 expected"))?;
            let primary = inst.borrow().props.get("PrimaryPart").cloned().and_then(|v| as_instance(&v));
            if let Some(p) = primary {
                let rot = read_cframe_rot(i, &p);
                let cf = crate::roblox_data::mk_cframe(i, [target.0, target.1, target.2], rot);
                set_instance_prop(i, &p, "CFrame", cf)?;
            } else {
                i.note_simulated("Model:MoveTo without a PrimaryPart");
            }
            Ok(vec![])
        }
        "ScaleTo" => Ok(vec![]),
        "GetScale" => Ok(vec![Value::Num(1.0)]),
        "TakeDamage" => {
            let amount = arg(args, 0).as_f64().unwrap_or(0.0);
            let health = read_prop(i, &inst, "Health").and_then(|v| v.as_f64()).unwrap_or(100.0);
            let next = (health - amount).max(0.0);
            inst.borrow_mut().props.insert("Health".into(), Value::Num(next));
            fire_signal_by_name(i, &inst, "HealthChanged", vec![Value::Num(next)]);
            if next <= 0.0 {
                fire_signal_by_name(i, &inst, "Died", vec![]);
            }
            Ok(vec![])
        }
        "Move" | "ChangeState" => {
            if name == "ChangeState" {
                let state = arg(args, 0);
                fire_signal_by_name(i, &inst, "StateChanged", vec![state]);
            } else {
                i.note_simulated("Humanoid movement is not simulated");
            }
            Ok(vec![])
        }
        "EquipTool" | "UnequipTools" => Ok(vec![]),
        "GetState" => Ok(vec![enum_item(i, "HumanoidStateType", "Running")]),
        "LoadAnimation" => {
            let animation = arg(args, 0);
            let mut fields = BTreeMap::new();
            fields.insert("Animation".to_string(), animation);
            fields.insert("IsPlaying".to_string(), Value::Bool(false));
            fields.insert("Speed".to_string(), Value::Num(1.0));
            fields.insert("TimePosition".to_string(), Value::Num(0.0));
            fields.insert("Length".to_string(), Value::Num(0.0));
            Ok(vec![opaque_value(i, "AnimationTrack", fields)])
        }
        "GetPlayingAnimationTracks" => Ok(vec![Value::table()]),
        "IsKeyDown" => Ok(vec![Value::Bool(false)]),
        "GetKeysPressed" => Ok(vec![Value::table()]),
        "GetMouseLocation" => Ok(vec![crate::roblox_data::mk_vec2(i, 0.0, 0.0)]),
        "GetFocusedTextBox" => Ok(vec![Value::Nil]),
        "GetLastInputType" => Ok(vec![enum_item(i, "UserInputType", "None")]),
        "BindToRenderStep" | "UnbindFromRenderStep" => Ok(vec![]),
        "ReadVoxels" | "WriteVoxels" => Err(i.unsupported_api("Terrain voxel access")),
        "GetDataStore" | "GetOrderedDataStore" | "GetGlobalDataStore" => {
            if class != "DataStoreService" {
                return Err(lua_err(format!("{name} is not a valid member of {class}")));
            }
            let store_name = if name == "GetGlobalDataStore" {
                "global".to_string()
            } else {
                str_arg(args, 0, name)?
            };
            let scope = if name == "GetDataStore" {
                args.get(1).map(|v| v.as_string_lossy().unwrap_or_default()).unwrap_or_default()
            } else {
                String::new()
            };
            Ok(vec![get_data_store(i, &format!("{store_name}\u{0}{scope}"))])
        }
        "PreloadAsync" => Ok(vec![]),
        "GetCurrentPage" | "AdvanceToNextPage" => Ok(vec![Value::table()]),
        "GetActor" | "GetDebugId" => Ok(vec![Value::Nil]),
        _ => Err(lua_err(format!("{class}:{name} is not implemented"))),
    }
}

fn complete_tween_callback(i: &mut Interp, args: &[Value], inst: &InstanceRef, which: &str) {
    if let Some(cb) = args.iter().find(|v| v.as_function().is_some()).cloned() {
        if let Err(Flow::Error(e)) = i.call_value(&cb, vec![Value::Bool(true)]) {
            if !e.fatal {
                // A budget failure latches the stdout overflow flag; the
                // enclosing simulation continues but the run cannot verify.
                let _ = i.write_stdout(format!("[tween error] {}\n", e.message).as_bytes());
            }
        }
    }
    fire_signal_by_name(i, inst, "Changed", vec![Value::from_str(which)]);
}

fn debris_callback(i: &mut Interp, state: &mut Vec<Value>, _args: Vec<Value>) -> LuaResult<Vec<Value>> {
    let target = state.first().cloned().unwrap_or(Value::Nil);
    if let Some(inst) = as_instance(&target) {
        if !inst.borrow().destroyed {
            destroy_tree(i, &inst);
        }
    }
    Ok(Vec::new())
}

fn opaque_method(
    i: &mut Interp,
    kind: &str,
    fields: &RefCell<BTreeMap<String, Value>>,
    name: &str,
    args: &[Value],
) -> LuaResult<Vec<Value>> {
    match kind {
        "Tween" => match name {
            "Play" => {
                fields
                    .borrow_mut()
                    .insert("PlaybackState".into(), enum_item(i, "PlaybackState", "Playing"));
                let target = fields.borrow().get("Instance").cloned().and_then(|v| as_instance(&v));
                let goal_entries = fields
                    .borrow()
                    .get("Goal")
                    .cloned()
                    .and_then(|v| v.as_table())
                    .map(|t| t.borrow().entries());
                if let (Some(target), Some(entries)) = (target, goal_entries) {
                    let mut applied = Vec::new();
                    for (k, v) in entries {
                        if let Value::Str(key) = k {
                            let key = String::from_utf8_lossy(&key).into_owned();
                            if key != "Parent" && key != "Name" {
                                set_instance_prop(i, &target, &key, v)?;
                                applied.push(key);
                            }
                        }
                    }
                    i.trace.borrow_mut().push(TraceKind::Signal, i.line, format!("Tween applied {} properties", applied.len()), None);
                }
                let completed_state = enum_item(i, "PlaybackState", "Completed");
                fields
                    .borrow_mut()
                    .insert("PlaybackState".into(), completed_state.clone());
                let completed_signal = fields.borrow().get("Completed").cloned();
                if let Some(sig) = completed_signal {
                    if let Value::UserData(u) = &sig {
                        if let UserDataKind::Signal(s) = &u.kind {
                            fire_signal(i, s, vec![completed_state]);
                        }
                    }
                }
                Ok(vec![])
            }
            "Pause" => {
                let playing = matches!(
                    fields.borrow().get("PlaybackState"),
                    Some(Value::UserData(u))
                        if matches!(&u.kind, UserDataKind::EnumItem { enum_name, item, .. }
                            if enum_name == "PlaybackState" && item == "Playing")
                );
                if playing {
                    fields
                        .borrow_mut()
                        .insert("PlaybackState".into(), enum_item(i, "PlaybackState", "Paused"));
                }
                Ok(vec![])
            }
            "Cancel" => {
                fields
                    .borrow_mut()
                    .insert("PlaybackState".into(), enum_item(i, "PlaybackState", "Cancelled"));
                Ok(vec![])
            }
            _ => Err(lua_err(format!("Tween:{name} is not implemented"))),
        },
        "AnimationTrack" => match name {
            "Play" | "Stop" => {
                fields.borrow_mut().insert("IsPlaying".into(), Value::Bool(name == "Play"));
                Ok(vec![])
            }
            "AdjustSpeed" => {
                fields.borrow_mut().insert("Speed".into(), arg(args, 0));
                Ok(vec![])
            }
            "GetTimeOfKeyframe" => Ok(vec![Value::Num(0.0)]),
            _ => Err(lua_err(format!("AnimationTrack:{name} is not implemented"))),
        },
        "Path" => match name {
            "ComputeAsync" => {
                i.note_simulated("PathfindingService:ComputeAsync produces no path");
                Ok(vec![])
            }
            "GetWaypoints" => Ok(vec![Value::table()]),
            "Destroy" => Ok(vec![]),
            _ => Err(lua_err(format!("Path:{name} is not implemented"))),
        },
        "Mouse" => match name {
            "GetMouse" => Ok(vec![Value::Nil]),
            _ => Err(lua_err(format!("Mouse:{name} is not implemented"))),
        },
        "DataStore" => match name {
            "GetAsync" => {
                let key = str_arg(args, 0, "GetAsync")?;
                let data = data_table(fields);
                let v = data.borrow().get_str(&key);
                Ok(vec![v])
            }
            "SetAsync" => {
                let key = str_arg(args, 0, "SetAsync")?;
                let value = arg(args, 1);
                let data = data_table(fields);
                data.borrow_mut().set_str(&key, value);
                i.note_simulated("DataStore is process-local in the analysis runtime");
                Ok(vec![])
            }
            "UpdateAsync" => {
                let key = str_arg(args, 0, "UpdateAsync")?;
                let transform = arg(args, 1);
                let data = data_table(fields);
                let old = data.borrow().get_str(&key);
                let new = match i.call_value(&transform, vec![old]) {
                    Ok(mut vals) => vals.drain(..).next().unwrap_or(Value::Nil),
                    Err(Flow::Error(e)) if !e.fatal => Value::Nil,
                    Err(other) => return Err(other),
                };
                data.borrow_mut().set_str(&key, new.clone());
                Ok(vec![new])
            }
            "RemoveAsync" => {
                let key = str_arg(args, 0, "RemoveAsync")?;
                let data = data_table(fields);
                let old = data.borrow().get_str(&key);
                data.borrow_mut().set_str(&key, Value::Nil);
                Ok(vec![old])
            }
            "IncrementAsync" => {
                let key = str_arg(args, 0, "IncrementAsync")?;
                let delta = arg(args, 1).as_f64().unwrap_or(0.0);
                let data = data_table(fields);
                let old = data.borrow().get_str(&key).as_f64().unwrap_or(0.0);
                let new = Value::Num(old + delta);
                data.borrow_mut().set_str(&key, new.clone());
                Ok(vec![new])
            }
            "GetSortedAsync" => {
                let mut page = BTreeMap::new();
                let mut items = Table::new();
                let data = data_table(fields);
                let mut keys: Vec<String> = Vec::new();
                for (k, _) in data.borrow().entries() {
                    if let Value::Str(s) = k {
                        keys.push(String::from_utf8_lossy(&s).into_owned());
                    }
                }
                keys.sort();
                for (n, key) in keys.iter().enumerate() {
                    items.set_int(n as i64 + 1, data.borrow().get_str(key));
                }
                page.insert("Items".to_string(), Value::Table(Rc::new(RefCell::new(items))));
                Ok(vec![opaque_value(i, "DataStorePage", page)])
            }
            "GetVersionAsync" | "RemoveVersionAsync" => Ok(vec![Value::Nil]),
            _ => Err(lua_err(format!("DataStore:{name} is not implemented"))),
        },
        "DataStorePage" => match name {
            "AdvanceToNextPageAsync" => Ok(vec![]),
            _ => Err(lua_err(format!("DataStorePage:{name} is not implemented"))),
        },
        _ => Err(lua_err(format!("{kind}:{name} is not implemented"))),
    }
}

fn data_table(fields: &RefCell<BTreeMap<String, Value>>) -> TableRef {
    if let Some(Value::Table(t)) = fields.borrow().get("Data").cloned() {
        return t;
    }
    let t: TableRef = Rc::new(RefCell::new(Table::new()));
    fields.borrow_mut().insert("Data".to_string(), Value::Table(t.clone()));
    t
}

fn opaque_value(i: &Interp, kind: &str, fields: BTreeMap<String, Value>) -> Value {
    let mt = i.world.borrow_mut().mts.get(kind).cloned();
    Value::UserData(Rc::new(UserData {
        kind: UserDataKind::Opaque { kind: kind.to_string(), fields: RefCell::new(fields) },
        metatable: RefCell::new(mt),
    }))
}

