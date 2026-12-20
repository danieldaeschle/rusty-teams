ALTER TABLE agent_reaction_proposals ADD COLUMN action TEXT NOT NULL DEFAULT 'react';
ALTER TABLE agent_reaction_proposals ADD COLUMN text TEXT;
ALTER TABLE agent_reaction_proposals ADD COLUMN mentions TEXT NOT NULL DEFAULT '[]';
