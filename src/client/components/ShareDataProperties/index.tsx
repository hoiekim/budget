import { useState } from "react";
import { DEMO_USERNAME } from "client/common";
import {
  ButtonRow,
  KeyValue,
  Properties,
  Property,
  PropertyLabel,
  Row,
  useAppContext,
  useSharing,
} from "client";
import "./index.css";

/**
 * Invite someone to share data: the page "Add User" opens from the
 * settings' Sharing With section. Once the invitation is sent the page
 * closes, and the settings list it under Sent Invitation.
 */
export const ShareDataProperties = () => {
  const { user, router } = useAppContext();
  const { invite } = useSharing();

  const [target, setTarget] = useState("");
  const [isSending, setIsSending] = useState(false);
  const [inviteError, setInviteError] = useState<string>();

  if (!user || user.username === DEMO_USERNAME) return null;

  const onClickInvite = async () => {
    setIsSending(true);
    const failure = await invite(target.trim());
    setIsSending(false);
    setInviteError(failure);
    if (failure) return;
    setTarget("");
    router.back();
  };

  return (
    <Properties className="ShareDataProperties">
      <PropertyLabel>Share&nbsp;Data</PropertyLabel>
      <Property>
        <Row className="instructions">
          <span className="propertyName disabled">
            Whoever accepts sees and edits everything here, and you everything of theirs. An
            invitation sent to an email address reaches whoever signs in with it in the next 30
            days, even if they have no account yet.
          </span>
        </Row>
        <KeyValue name="User">
          <input
            type="text"
            aria-label="Username or email address to share data with"
            placeholder="Their username or email"
            value={target}
            onChange={(e) => setTarget(e.target.value)}
            disabled={isSending}
            maxLength={255}
            autoCapitalize="none"
            autoCorrect="off"
          />
        </KeyValue>
        {inviteError && (
          <Row>
            <span className="propertyName disabled">{inviteError}</span>
          </Row>
        )}
        <ButtonRow type="button" onClick={onClickInvite} disabled={isSending || !target.trim()}>
          Send&nbsp;Invitation
        </ButtonRow>
      </Property>
    </Properties>
  );
};
