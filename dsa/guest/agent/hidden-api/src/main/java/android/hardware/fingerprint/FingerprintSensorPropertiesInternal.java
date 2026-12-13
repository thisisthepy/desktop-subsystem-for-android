package android.hardware.fingerprint;

import android.hardware.biometrics.SensorPropertiesInternal;

/** A fingerprint sensor's properties as the framework keeps them (hidden); declarations only. */
public class FingerprintSensorPropertiesInternal extends SensorPropertiesInternal {
    private FingerprintSensorPropertiesInternal() {
        throw new RuntimeException("Stub!");
    }
}
