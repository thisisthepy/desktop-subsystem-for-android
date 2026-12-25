package android.hardware.fingerprint;

import android.os.IBinder;
import android.os.IInterface;
import android.os.RemoteException;
import java.util.List;

/**
 * The fingerprint service's binder interface, the part the agent calls (the same in Android 16
 * and 17); declarations only.
 */
public interface IFingerprintService extends IInterface {
    List<FingerprintSensorPropertiesInternal> getSensorPropertiesInternal(String opPackageName)
            throws RemoteException;

    long enroll(IBinder token, byte[] hardwareAuthToken, int userId, IFingerprintServiceReceiver receiver,
            String opPackageName, int enrollReason, FingerprintEnrollOptions options) throws RemoteException;

    void generateChallenge(IBinder token, int sensorId, int userId, IFingerprintServiceReceiver receiver,
            String opPackageName) throws RemoteException;

    void revokeChallenge(IBinder token, int sensorId, int userId, String opPackageName, long challenge)
            throws RemoteException;

    boolean hasEnrolledFingerprints(int sensorId, int userId, String opPackageName) throws RemoteException;

    abstract class Stub {
        public static IFingerprintService asInterface(IBinder binder) {
            throw new RuntimeException("Stub!");
        }
    }
}
