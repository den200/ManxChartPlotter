-- The host functions that S-100 Part 13 asks of a program that runs the rules.
-- `host` is the chart, given by rules.rs. An object is named by its number.
-- The point of object 7 is '7#P', its surface '7#S', its outline '7#R', and
-- chart edge 12 is 'E12'.
local host = ...

HostGetFeatureTypeCodes = function() return host.features end
HostGetInformationTypeCodes = function() return host.information end
HostGetSimpleAttributeTypeCodes = function() return host.simple end
HostGetComplexAttributeTypeCodes = function() return host.complex end
HostGetRoleTypeCodes = function() return host.roles end
HostGetInformationAssociationTypeCodes = function() return { 'SpatialAssociation', 'AdditionalInformation' } end
HostGetFeatureAssociationTypeCodes = function() return { 'StructureEquipment', 'TextAssociation' } end
HostGetFeatureTypeInfo = host.feature_info
HostGetInformationTypeInfo = host.information_info
HostGetComplexAttributeTypeInfo = host.complex_info
HostGetSimpleAttributeTypeInfo = function(code) return { ValueType = host.value_type(code) } end

HostGetFeatureIDs = function() return host.ids end
HostFeatureGetCode = host.class
HostFeatureGetSimpleAttribute = host.simple_attribute
HostFeatureGetComplexAttributeCount = host.complex_count

local function association(kind, id)
	return CreateSpatialAssociation(kind, id, Orientation.Forward)
end

function HostFeatureGetSpatialAssociations(id)
	local kind = host.primitive(id)
	local out
	if kind == 'Point' then
		out = association('Point', id .. '#P')
	elseif kind == 'Line' then
		out = association('Curve', id .. '#C')
	else
		out = association('Surface', id .. '#S')
	end
	return { Type = 'array:SpatialAssociation', out }
end

function HostGetSpatial(sid)
	local id, part = sid:match('^(.*)#(%a)$')
	if part == 'P' then
		return CreatePoint(host.point(id))
	elseif part == 'S' then
		return CreateSurface(association(host.by_edge(id) and 'CompositeCurve' or 'Curve', id .. '#R'), { Type = 'array:SpatialAssociation' })
	elseif part == 'R' and host.by_edge(id) then
		local curves = { Type = 'array:SpatialAssociation' }
		for i, edge in ipairs(host.edges(id)) do
			curves[i] = association('Curve', 'E' .. edge)
		end
		return CreateCompositeCurve(curves)
	end
end

HostSpatialGetAssociatedFeatureIDs = host.features_at

HostFeatureGetAssociatedFeatureIDs = function() return {} end
HostFeatureGetAssociatedInformationIDs = function() return {} end

-- The one information type here: how well the position is known.
function HostSpatialGetAssociatedInformationIDs(sid, association)
	local id = sid:match('^(%d+)#')
	if association == 'SpatialAssociation' and id and host.quality(id) then
		return { id }
	end
	return {}
end
HostInformationTypeGetCode = function() return 'SpatialQuality' end
HostInformationTypeGetComplexAttributeCount = function() return 0 end
function HostInformationTypeGetSimpleAttribute(id, _, code)
	return { code == 'qualityOfHorizontalMeasurement' and host.quality(id) or nil }
end

function HostDebuggerEntry(kind, message)
	if kind == 'trace' then host.trace(message) end
end

function HostPortrayalEmit(id, instructions)
	host.emit(id, instructions)
	return true
end

local parameters = { Type = 'array:ContextParameter' }
for i, p in ipairs(host.settings) do
	parameters[i] = PortrayalCreateContextParameter(p[1], p[2], p[3])
end
PortrayalInitializeContextParameters(parameters)
PortrayalMain(host.to_draw)
